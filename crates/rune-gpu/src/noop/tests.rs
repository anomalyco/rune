use core::num::NonZeroU32;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};

use crate::types::{
    Backends, BufferDescriptor, BufferSize, BufferUsages, CommandEncoderDescriptor,
    CompositeAlphaMode, DeviceDescriptor, DeviceLostReason, ErrorFilter, Extent3d,
    ImageSubresourceRange, InstanceDescriptor, Limits, MapMode, Origin3d, PollError, PollStatus,
    PollType,
    PresentMode, RequestAdapterOptions, SubmissionIndex, SurfaceConfiguration, SurfaceTargetUnsafe,
    TexelCopyBufferInfo, TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::dispatch::{NativeOrNoop, selects_noop};
use super::exports::{self, util::DeviceExt as _};

fn enabled_instance() -> exports::Instance {
    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.backends = Backends::NOOP;
    desc.backend_options.noop.enable = true;
    exports::Instance::new(desc)
}

fn open_device(instance: &exports::Instance) -> (exports::Adapter, exports::Device, exports::Queue) {
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .expect("noop adapter");
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("noop device");
    (adapter, device, queue)
}

#[test]
fn surface_refuses_configure_and_reports_validation_error() {
    let instance = enabled_instance();
    let (adapter, device, _queue) = open_device(&instance);

    let surface = instance
        .create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Xcb(XcbDisplayHandle::new(
                Some(NonNull::dangling()),
                0,
            ))),
            raw_window_handle: RawWindowHandle::Xcb(XcbWindowHandle::new(
                NonZeroU32::new(1).unwrap(),
            )),
        })
        .expect("noop surface creation");

    let caps = surface.get_capabilities(&adapter);
    assert!(caps.formats.is_empty());
    assert!(!adapter.is_surface_supported(&surface));

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let config = SurfaceConfiguration {
        usage: TextureUsages::RENDER_ATTACHMENT,
        format: TextureFormat::Bgra8UnormSrgb,
        color_space: Default::default(),
        width: 200,
        height: 80,
        present_mode: PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: CompositeAlphaMode::PreMultiplied,
        view_formats: vec![],
    };
    surface.configure(&device, &config);
    let err = rune_core::task::block_on(scope.pop()).expect("validation error captured");
    assert!(
        err.to_string().starts_with("Validation Error: In Surface::configure"),
        "unexpected error: {err}"
    );
    assert!(matches!(
        surface.get_current_texture(),
        exports::CurrentSurfaceTexture::Validation
    ));
}

#[test]
fn destroy_defers_device_lost_until_poll_matching_gpu_surface_tests() {
    let instance = enabled_instance();
    let (_adapter, device, _queue) = open_device(&instance);
    let lost_reason = Arc::new(Mutex::new(None::<DeviceLostReason>));
    let lr2 = Arc::clone(&lost_reason);
    device.set_device_lost_callback(Box::new(move |reason, _msg| {
        *lr2.lock().unwrap() = Some(reason);
    }));

    // Destroy marks the device invalid without firing the callback until poll.
    device.destroy();
    assert!(!device.is_lost());
    assert!(lost_reason.lock().unwrap().is_none());

    // Configure on a destroyed device does NOT emit a validation error; poll fires DeviceLost.
    let surface = instance
        .create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: None,
            raw_window_handle: RawWindowHandle::Xcb(XcbWindowHandle::new(
                NonZeroU32::new(1).unwrap(),
            )),
        })
        .unwrap();
    let scope = device.push_error_scope(ErrorFilter::Validation);
    surface.configure(
        &device,
        &SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: TextureFormat::Bgra8Unorm,
            color_space: Default::default(),
            width: 64,
            height: 64,
            present_mode: PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: vec![],
        },
    );
    assert!(rune_core::task::block_on(scope.pop()).is_none());

    device.poll(PollType::Poll).unwrap();
    assert!(device.is_lost());
    assert_eq!(*lost_reason.lock().unwrap(), Some(DeviceLostReason::Destroyed));
}

#[test]
fn buffer_write_copy_clear_and_readback_roundtrip() {
    let instance = enabled_instance();
    let (_adapter, device, queue) = open_device(&instance);

    let src = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("src"),
        contents: &[1, 2, 3, 4, 5, 6, 7, 8],
        usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
    });
    let dst = device.create_buffer(&BufferDescriptor {
        label: Some("dst"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    queue.write_buffer(&src, 4, &[9, 10, 11, 12]);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(8));
    enc.clear_buffer(&dst, 8, Some(8));

    let done = Arc::new(AtomicBool::new(false));
    let done2 = Arc::clone(&done);
    enc.map_buffer_on_submit(&dst, MapMode::Read, .., move |res| {
        assert!(res.is_ok());
        done2.store(true, Ordering::Release);
    });
    queue.submit([enc.finish()]);
    assert!(!done.load(Ordering::Acquire));
    device.poll(PollType::wait_indefinitely()).unwrap();
    assert!(done.load(Ordering::Acquire));

    let view = dst.slice(..).get_mapped_range().unwrap();
    assert_eq!(&*view, &[1, 2, 3, 4, 9, 10, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0]);
    drop(view);
    dst.unmap();
}

#[test]
fn separate_instances_produce_distinct_device_keys_and_live_counters() {
    let (_a1, d1, _q1) = open_device(&enabled_instance());
    let (_a2, d2, _q2) = open_device(&enabled_instance());
    assert_ne!(d1.key(), d2.key());
    assert_ne!(d1, d2);

    let tex = d1.create_texture(&exports::TextureDescriptor {
        label: Some("t"),
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    assert_eq!(tex.width(), 16);
    assert_eq!(tex.height(), 16);
    let _view = tex.create_view(&TextureViewDescriptor::default());
    #[cfg(feature = "test-gpu-counters")]
    {
        let c = d1.get_internal_counters();
        assert_eq!(c.hal.textures.read(), 1);
        assert_eq!(c.hal.texture_views.read(), 1);
    }
    let _ = _view;
}

#[test]
fn native_or_noop_dispatch_selects_without_heap_vtable() {
    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.backends = Backends::VULKAN;
    assert!(!selects_noop(&desc));
    desc.backends = Backends::NOOP;
    desc.backend_options.noop.enable = true;
    assert!(selects_noop(&desc));

    let handle: NativeOrNoop<u32, &str> = NativeOrNoop::Noop("noop");
    assert!(handle.is_noop());
    assert!(!handle.is_native());
    assert_eq!(handle.as_noop(), Some(&"noop"));
}
#[test]
fn map_unmap_remap_stale_callback_does_not_clobber_new_mapping() {
    let instance = enabled_instance();
    let (_adapter, device, _queue) = open_device(&instance);
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("gen"),
        size: 16,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let first_res = Arc::new(Mutex::new(None::<bool>));
    let second_res = Arc::new(Mutex::new(None::<bool>));
    let f1 = Arc::clone(&first_res);
    let f2 = Arc::clone(&second_res);
    buf.slice(..).map_async(MapMode::Read, move |r| {
        *f1.lock().unwrap() = Some(r.is_ok());
    });
    buf.unmap();
    buf.slice(..).map_async(MapMode::Read, move |r| {
        *f2.lock().unwrap() = Some(r.is_ok());
    });
    device.poll(PollType::Poll).unwrap();
    assert_eq!(*first_res.lock().unwrap(), Some(false), "stale callback must fail");
    assert_eq!(*second_res.lock().unwrap(), Some(true), "new mapping must succeed");
    assert!(buf.slice(..).get_mapped_range().is_ok());
    buf.unmap();
}

#[test]
#[should_panic(expected = "out of bounds")]
fn buffer_slice_out_of_bounds_panics_instead_of_clamping() {
    let instance = enabled_instance();
    let (_adapter, device, _queue) = open_device(&instance);
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("small"),
        size: 16,
        usage: BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let _slice = buf.slice(0..32);
}

#[test]
fn oversized_buffer_reports_oom_instead_of_allocating_zero_bytes() {
    let instance = enabled_instance();
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .expect("noop adapter");
    let (device, _queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: Limits { max_buffer_size: u64::MAX, ..Limits::defaults() },
        ..DeviceDescriptor::default()
    }))
    .expect("noop device");
    let scope = device.push_error_scope(ErrorFilter::OutOfMemory);
    let _buf = device.create_buffer(&BufferDescriptor {
        label: Some("huge"),
        size: u64::MAX,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
}

#[test]
fn render_and_compute_pass_bind_group_ergonomics_and_forget_lifetime() {
    let instance = enabled_instance();
    let (_adapter, device, _queue) = open_device(&instance);
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &[],
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[],
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp: exports::RenderPass<'static> = enc
            .begin_render_pass(&exports::RenderPassDescriptor::default())
            .forget_lifetime();
        rp.set_bind_group(0, &bg, &[]);
        rp.set_bind_group(0, None, &[]);
    }
    {
        let mut cp: exports::ComputePass<'static> = enc
            .begin_compute_pass(&exports::ComputePassDescriptor::default())
            .forget_lifetime();
        cp.set_bind_group(0, &bg, &[]);
        cp.set_bind_group(0, None, &[]);
    }
    let _cb = enc.finish();
}

#[test]
fn create_buffer_rejects_invalid_size_usage_and_alignment_with_validation() {
    let (_adapter, device, _queue) = open_device(&enabled_instance());
    let max = device.limits().max_buffer_size;
    let cases = [
        ("over_max", max + 4, BufferUsages::COPY_DST, false),
        ("empty_usage", 16, BufferUsages::empty(), false),
        ("unknown_bits", 16, BufferUsages::from_bits_retain(1 << 31), false),
        ("rw_map", 16, BufferUsages::MAP_READ | BufferUsages::MAP_WRITE, false),
        ("unaligned_mapped", 6, BufferUsages::COPY_DST, true),
    ];
    for (label, size, usage, mapped_at_creation) in cases {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let buf = device.create_buffer(&BufferDescriptor {
            label: Some(label),
            size,
            usage,
            mapped_at_creation,
        });
        assert!(rune_core::task::block_on(scope.pop()).is_some(), "{label}: expected validation error");
        assert!(buf.slice(..).get_mapped_range().is_err(), "{label}: invalid buffer must stay unmapped");
    }
}

#[test]
fn work_done_orders_after_map_drops_unsubmitted_and_poll_respects_index() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let unsubmitted_ran = Arc::new(AtomicBool::new(false));
    let ur = Arc::clone(&unsubmitted_ran);
    let enc_drop = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_drop.on_submitted_work_done(move || ur.store(true, Ordering::Release));
    drop(enc_drop.finish());
    device.poll(PollType::wait_indefinitely()).unwrap();
    assert!(!unsubmitted_ran.load(Ordering::Acquire));

    let make_buf = || {
        device.create_buffer(&BufferDescriptor {
            label: None,
            size: 16,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    let (b1, b2) = (make_buf(), make_buf());
    let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let (e1, e2) = (Arc::clone(&events), Arc::clone(&events));
    enc1.on_submitted_work_done(move || e1.lock().unwrap().push("done_1"));
    enc1.map_buffer_on_submit(&b1, MapMode::Read, .., move |r| {
        assert!(r.is_ok());
        e2.lock().unwrap().push("map_1");
    });
    let s1 = queue.submit([enc1.finish()]);

    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let (e3, e4) = (Arc::clone(&events), Arc::clone(&events));
    enc2.on_submitted_work_done(move || e3.lock().unwrap().push("done_2"));
    enc2.map_buffer_on_submit(&b2, MapMode::Read, .., move |r| {
        assert!(r.is_ok());
        e4.lock().unwrap().push("map_2");
    });
    let s2 = queue.submit([enc2.finish()]);

    device.poll(PollType::Wait { submission_index: Some(s1), timeout: None }).unwrap();
    assert_eq!(*events.lock().unwrap(), vec!["map_1", "done_1"]);

    let bad = device.poll(PollType::Wait {
        submission_index: Some(SubmissionIndex::new(s2.index + 1)),
        timeout: None,
    });
    assert!(matches!(bad, Err(PollError::WrongSubmissionIndex(req, last)) if req == s2.index + 1 && last == s2.index));

    device.poll(PollType::Wait { submission_index: Some(s2), timeout: None }).unwrap();
    assert_eq!(*events.lock().unwrap(), vec!["map_1", "done_1", "map_2", "done_2"]);
    b1.unmap();
    b2.unmap();
}

#[test]
fn texture_subrect_b2t_t2t_self_copy_and_t2b_preserves_neighbors_and_zeros() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("tex"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let up = device.create_buffer(&BufferDescriptor {
        label: Some("up"),
        size: 512,
        usage: BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    {
        let mut v = up.slice(..).get_mapped_range_mut().unwrap();
        v[0..8].copy_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        v[256..264].copy_from_slice(&[7, 8, 9, 255, 10, 11, 12, 255]);
    }
    up.unmap();
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("rb"),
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
        TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: Origin3d { x: 1, y: 1, z: 0 }, aspect: TextureAspect::All },
        sub,
    );
    enc.copy_texture_to_texture(
        TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: Origin3d { x: 1, y: 1, z: 0 }, aspect: TextureAspect::All },
        TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: Origin3d { x: 2, y: 2, z: 0 }, aspect: TextureAspect::All },
        sub,
    );
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) },
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).unwrap();
    let view = rb.slice(..).get_mapped_range().unwrap();
    let px = |x: usize, y: usize| &view[y * 256 + x * 4..y * 256 + x * 4 + 4];
    assert_eq!(px(0, 0), &[0, 0, 0, 0]);
    assert_eq!(px(1, 1), &[1, 2, 3, 255]);
    assert_eq!(px(2, 1), &[4, 5, 6, 255]);
    assert_eq!(px(1, 2), &[7, 8, 9, 255]);
    assert_eq!(px(2, 2), &[1, 2, 3, 255]);
    assert_eq!(px(3, 2), &[4, 5, 6, 255]);
    assert_eq!(px(2, 3), &[7, 8, 9, 255]);
    assert_eq!(px(3, 3), &[10, 11, 12, 255]);
    assert_eq!(px(3, 0), &[0, 0, 0, 0]);
    drop(view);
    rb.unmap();

    // Unallocated metadata-only textures allocate zero bytes and read back zeroes.
    let huge = device.create_texture(&exports::TextureDescriptor {
        label: Some("huge"),
        size: Extent3d { width: 65536, height: 65536, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    queue.write_buffer(&rb, 0, &[0xFF; 4]);
    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_texture_to_buffer(
        huge.as_image_copy(),
        TexelCopyBufferInfo { buffer: &rb, layout: TexelCopyBufferLayout::default() },
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    );
    enc2.map_buffer_on_submit(&rb, MapMode::Read, 0..4, |r| assert!(r.is_ok()));
    queue.submit([enc2.finish()]);
    device.poll(PollType::wait_indefinitely()).unwrap();
    assert_eq!(&*rb.slice(0..4).get_mapped_range().unwrap(), &[0, 0, 0, 0]);
    rb.unmap();
}

#[test]
fn create_buffer_init_invalid_usage_reports_validation_without_panicking() {
    let (_adapter, device, _queue) = open_device(&enabled_instance());
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("bad_init"),
        contents: &[1, 2, 3, 4],
        usage: BufferUsages::empty(),
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert!(buf.slice(..).get_mapped_range().is_err());
}

#[test]
fn texture_copy_validation_rejects_unaligned_compressed_missing_strides_and_reports_oom() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let bc1 = device.create_texture(&exports::TextureDescriptor {
        label: Some("bc1"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Bc1RgbaUnorm,
        usage: TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let block = [0u8; 8];
    let bad_origin = device.push_error_scope(ErrorFilter::Validation);
    queue.write_texture(
        TexelCopyTextureInfo { texture: &bc1, mip_level: 0, origin: Origin3d { x: 2, y: 0, z: 0 }, aspect: TextureAspect::All },
        &block,
        TexelCopyBufferLayout::default(),
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    assert!(rune_core::task::block_on(bad_origin.pop()).is_some(), "unaligned compressed origin");

    let bad_size = device.push_error_scope(ErrorFilter::Validation);
    queue.write_texture(
        TexelCopyTextureInfo { texture: &bc1, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All },
        &block,
        TexelCopyBufferLayout::default(),
        Extent3d { width: 2, height: 4, depth_or_array_layers: 1 },
    );
    assert!(rune_core::task::block_on(bad_size.pop()).is_some(), "unaligned compressed size");

    let arr = device.create_texture(&exports::TextureDescriptor {
        label: Some("arr"),
        size: Extent3d { width: 2, height: 2, depth_or_array_layers: 2 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let data = [0u8; 32];
    let bad_rpi = device.push_error_scope(ErrorFilter::Validation);
    queue.write_texture(
        arr.as_image_copy(),
        &data,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: None },
        Extent3d { width: 2, height: 2, depth_or_array_layers: 2 },
    );
    assert!(rune_core::task::block_on(bad_rpi.pop()).is_some(), "missing rows_per_image for depth > 1");

    let bad_bpr = device.push_error_scope(ErrorFilter::Validation);
    queue.write_texture(
        arr.as_image_copy(),
        &data[..16],
        TexelCopyBufferLayout { offset: 0, bytes_per_row: None, rows_per_image: None },
        Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
    );
    assert!(rune_core::task::block_on(bad_bpr.pop()).is_some(), "missing bytes_per_row for height > 1");

    let huge = device.create_texture(&exports::TextureDescriptor {
        label: Some("huge_oom"),
        size: Extent3d { width: 1 << 31, height: 1 << 30, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let oom = device.push_error_scope(ErrorFilter::OutOfMemory);
    queue.write_texture(
        huge.as_image_copy(),
        &[1, 2, 3, 4],
        TexelCopyBufferLayout::default(),
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    );
    assert!(rune_core::task::block_on(oom.pop()).is_some(), "expected OOM on unallocatable mip write");
}

#[test]
fn concurrent_submits_order_callbacks_and_publish_monotonically() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let events = Arc::new(Mutex::new(Vec::<(usize, &'static str)>::new()));
    let indices = Arc::new(Mutex::new(Vec::new()));
    let bufs: Vec<_> = (0..4)
        .map(|_| {
            device.create_buffer(&BufferDescriptor {
                label: None,
                size: 16,
                usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        })
        .collect();
    std::thread::scope(|s| {
        for (id, buf) in bufs.iter().cloned().enumerate() {
            let (d, q, ev, idx_log) = (device.clone(), queue.clone(), Arc::clone(&events), Arc::clone(&indices));
            s.spawn(move || {
                let mut enc = d.create_command_encoder(&CommandEncoderDescriptor::default());
                let (e1, e2) = (Arc::clone(&ev), Arc::clone(&ev));
                enc.on_submitted_work_done(move || e1.lock().unwrap().push((id, "done")));
                enc.map_buffer_on_submit(&buf, MapMode::Read, .., move |r| {
                    assert!(r.is_ok());
                    e2.lock().unwrap().push((id, "map"));
                });
                let sub = q.submit([enc.finish()]);
                idx_log.lock().unwrap().push(sub.index);
                d.poll(PollType::Wait { submission_index: Some(sub), timeout: None }).unwrap();
            });
        }
    });
    for buf in &bufs {
        buf.unmap();
    }
    let mut got = indices.lock().unwrap().clone();
    got.sort_unstable();
    assert_eq!(got, vec![1, 2, 3, 4]);
    let log = events.lock().unwrap();
    assert_eq!(log.len(), 8);
    for id in 0..4usize {
        let map_pos = log.iter().position(|e| *e == (id, "map")).unwrap();
        let done_pos = log.iter().position(|e| *e == (id, "done")).unwrap();
        assert!(map_pos < done_pos, "submission {id}: map must precede work_done");
    }
}

#[test]
fn uncaptured_submit_error_handler_can_reenter_submit_without_deadlocking() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let ran = Arc::new(AtomicBool::new(false));
    let (ran_cb, dev_cb, queue_cb) = (Arc::clone(&ran), device.clone(), queue.clone());
    device.on_uncaptured_error(Arc::new(move |_| {
        let nested = dev_cb.create_command_encoder(&CommandEncoderDescriptor::default());
        let nested_idx = queue_cb.submit([nested.finish()]);
        assert!(nested_idx.index >= 2);
        ran_cb.store(true, Ordering::Release);
    }));
    let bc1 = device.create_texture(&exports::TextureDescriptor {
        label: Some("bc1_reenter"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Bc1RgbaUnorm,
        usage: TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let src = device.create_buffer(&BufferDescriptor {
        label: Some("bc1_src"),
        size: 16,
        usage: BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_texture(
        TexelCopyBufferInfo { buffer: &src, layout: TexelCopyBufferLayout::default() },
        TexelCopyTextureInfo { texture: &bc1, mip_level: 0, origin: Origin3d { x: 2, y: 0, z: 0 }, aspect: TextureAspect::All },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    let idx = queue.submit([enc.finish()]);
    assert_eq!(idx.index, 1);
    assert!(ran.load(Ordering::Acquire));
}

#[test]
fn stale_mutable_view_drop_after_unmap_does_not_clobber_buffer() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("stale_view"),
        size: 16,
        usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
        mapped_at_creation: true,
    });
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("stale_view_rb"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let read_buf = || {
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(&buf, 0, &readback, 0, Some(16));
        enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).unwrap();
        let view = readback.slice(..).get_mapped_range().unwrap();
        let bytes = view.to_vec();
        drop(view);
        readback.unmap();
        bytes
    };

    // Dropping a mutable view retained across `unmap()` must not overwrite later queue writes.
    let mut stale_unmap = buf.slice(0..8).get_mapped_range_mut().unwrap();
    stale_unmap.fill(0xAA);
    buf.unmap();
    queue.write_buffer(&buf, 0, &[0x11; 16]);
    drop(stale_unmap);
    assert_eq!(read_buf(), vec![0x11; 16]);

    // Dropping a stale mutable view across `unmap()` and a new write mapping must not clobber the
    // new mapping's committed bytes.
    buf.slice(0..8).map_async(MapMode::Write, |r| assert!(r.is_ok()));
    device.poll(PollType::wait_indefinitely()).unwrap();
    let mut stale_remap = buf.slice(0..8).get_mapped_range_mut().unwrap();
    stale_remap.fill(0xBB);
    buf.unmap();

    buf.slice(0..8).map_async(MapMode::Write, |r| assert!(r.is_ok()));
    device.poll(PollType::wait_indefinitely()).unwrap();
    let mut fresh = buf.slice(0..8).get_mapped_range_mut().unwrap();
    fresh.fill(0x22);
    drop(fresh);
    drop(stale_remap);
    buf.unmap();

    let mut expected = vec![0x22; 8];
    expected.extend_from_slice(&[0x11; 8]);
    assert_eq!(read_buf(), expected);
}

#[test]
fn buffer_and_texture_destroy_reclaim_backing_memory_and_ignore_post_destroy_ops() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("reclaim_buf"),
        size: 256,
        usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST | BufferUsages::MAP_WRITE,
        mapped_at_creation: true,
    });
    assert!(buf.allocated_capacity() >= 256);
    {
        let mut v = buf.slice(..).get_mapped_range_mut().unwrap();
        v.fill(0x55);
    }
    let mut stale = buf.slice(0..16).get_mapped_range_mut().unwrap();
    stale.fill(0xEE);

    let live_buf = device.create_buffer(&BufferDescriptor {
        label: Some("live_buf"),
        size: 16,
        usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    queue.write_buffer(&live_buf, 0, &[0x33; 16]);

    let tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("reclaim_tex"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 2,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    assert_eq!(tex.allocated_mip_capacity(), 0);
    queue.write_texture(
        tex.as_image_copy(),
        &[0x77; 64],
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    queue.write_texture(
        TexelCopyTextureInfo { texture: &tex, mip_level: 1, origin: Origin3d::ZERO, aspect: TextureAspect::All },
        &[0x88; 16],
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: Some(2) },
        Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
    );
    assert!(tex.allocated_mip_capacity() >= 80);

    let live_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("live_tex"),
        size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let sub2 = Extent3d { width: 2, height: 2, depth_or_array_layers: 1 };
    let layout2 = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: Some(2) };
    queue.write_texture(live_tex.as_image_copy(), &[0x44; 16], layout2, sub2);

    buf.destroy();
    tex.destroy();
    assert_eq!(buf.allocated_capacity(), 0);
    assert_eq!(tex.allocated_mip_capacity(), 0);
    assert!(buf.slice(..).get_mapped_range().is_err());
    drop(stale);
    assert_eq!(buf.allocated_capacity(), 0);

    assert!(queue.write_buffer_with(&buf, 0, BufferSize::new(16).unwrap()).is_none());
    let val_scope = device.push_error_scope(ErrorFilter::Validation);
    let invalid_buf = device.create_buffer(&BufferDescriptor {
        label: Some("invalid_buf"),
        size: 16,
        usage: BufferUsages::empty(),
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(val_scope.pop()).is_some());
    assert!(queue.write_buffer_with(&invalid_buf, 0, BufferSize::new(4).unwrap()).is_none());

    let scope = device.push_error_scope(ErrorFilter::Validation);
    queue.write_buffer(&buf, 0, &[0x99; 16]);
    queue.write_texture(
        tex.as_image_copy(),
        &[0x99; 64],
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&buf, 0, &live_buf, 0, Some(16));
    enc.copy_buffer_to_buffer(&invalid_buf, 0, &live_buf, 0, Some(16));
    enc.copy_buffer_to_buffer(&live_buf, 0, &buf, 0, Some(16));
    enc.clear_buffer(&buf, 0, Some(16));
    enc.copy_buffer_to_texture(
        TexelCopyBufferInfo { buffer: &live_buf, layout: layout2 },
        tex.as_image_copy(),
        sub2,
    );
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo { buffer: &live_buf, layout: layout2 },
        sub2,
    );
    enc.copy_texture_to_texture(live_tex.as_image_copy(), tex.as_image_copy(), sub2);
    enc.copy_texture_to_texture(tex.as_image_copy(), live_tex.as_image_copy(), sub2);
    enc.clear_texture(&tex, &ImageSubresourceRange::default());
    queue.submit([enc.finish()]);
    assert!(rune_core::task::block_on(scope.pop()).is_none());

    assert_eq!(buf.allocated_capacity(), 0);
    assert_eq!(tex.allocated_mip_capacity(), 0);

    live_buf.slice(..).map_async(MapMode::Read, |r| assert!(r.is_ok()));
    device.poll(PollType::wait_indefinitely()).unwrap();
    assert_eq!(&*live_buf.slice(..).get_mapped_range().unwrap(), &[0x33; 16]);
    live_buf.unmap();

    let mut enc_rb = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_rb.copy_texture_to_buffer(
        live_tex.as_image_copy(),
        TexelCopyBufferInfo { buffer: &live_buf, layout: layout2 },
        sub2,
    );
    enc_rb.map_buffer_on_submit(&live_buf, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc_rb.finish()]);
    device.poll(PollType::wait_indefinitely()).unwrap();
    assert_eq!(&*live_buf.slice(..).get_mapped_range().unwrap(), &[0x44; 16]);
    live_buf.unmap();
}

#[test]
fn wait_without_submission_index_reports_queue_empty_unless_callback_submits() {
    let (_adapter, device, queue) = open_device(&enabled_instance());
    let wait_all = || PollType::Wait {
        submission_index: None,
        timeout: Some(core::time::Duration::from_millis(10)),
    };
    assert_eq!(device.poll(wait_all()).unwrap(), PollStatus::QueueEmpty);

    let enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let follow_up_done = Arc::new(AtomicBool::new(false));
    let follow_up_flag = Arc::clone(&follow_up_done);
    let dev_cb = device.clone();
    let queue_cb = queue.clone();
    enc.on_submitted_work_done(move || {
        let next = dev_cb.create_command_encoder(&CommandEncoderDescriptor::default());
        next.on_submitted_work_done(move || follow_up_flag.store(true, Ordering::SeqCst));
        queue_cb.submit([next.finish()]);
    });
    queue.submit([enc.finish()]);

    assert_eq!(device.poll(wait_all()).unwrap(), PollStatus::WaitSucceeded);
    assert!(!follow_up_done.load(Ordering::SeqCst));
    assert_eq!(device.poll(wait_all()).unwrap(), PollStatus::QueueEmpty);
    assert!(follow_up_done.load(Ordering::SeqCst));
}