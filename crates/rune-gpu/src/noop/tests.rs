use core::num::NonZeroU32;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use raw_window_handle::{RawDisplayHandle, RawWindowHandle, XcbDisplayHandle, XcbWindowHandle};

use crate::types::{
    Backends, BufferDescriptor, BufferUsages, CommandEncoderDescriptor, CompositeAlphaMode,
    DeviceDescriptor, DeviceLostReason, ErrorFilter, Extent3d, InstanceDescriptor, MapMode,
    PollType, PresentMode, RequestAdapterOptions, SurfaceConfiguration, SurfaceTargetUnsafe,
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
    let (_adapter, device, _queue) = open_device(&instance);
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