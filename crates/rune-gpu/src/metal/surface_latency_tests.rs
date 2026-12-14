//! Tests for fast-path `CAMetalLayer.maximumDrawableCount` / `max_in_flight` updates on
//! `MetalSurface` without running a full `Surface::configure`.

#![allow(unsafe_code)]

use std::sync::atomic::Ordering;

use objc2::rc::Retained;
use objc2_quartz_core::CAMetalLayer;

use super::MetalSurface;

fn attach_offscreen_layer(
    instance: &wgpu::Instance,
) -> (Retained<CAMetalLayer>, wgpu::Surface<'static>) {
    let layer = CAMetalLayer::new();
    let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(
        Retained::as_ptr(&layer).cast_mut().cast::<std::ffi::c_void>(),
    );
    // SAFETY: `layer` is returned alongside `surface` and callers drop `surface` first.
    let surface = unsafe { instance.create_surface_unsafe(target) }.expect("MetalSurface");
    (layer, surface)
}

fn base_config(latency: u32) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 128,
        height: 96,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: latency,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: wgpu::SurfaceColorSpace::Auto,
    }
}

#[test]
fn set_metal_surface_frame_latency_promotes_and_demotes_without_reconfigure() {
    let instance = crate::metal::instance();
    let (layer, surface) = attach_offscreen_layer(&instance);
    let adapter =
        pollster::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, _queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");

    // Unconfigured surface refuses latency updates cleanly.
    assert!(!crate::set_metal_surface_frame_latency(&surface, 2));
    assert!(!crate::set_metal_surface_frame_latency(&surface, 1));

    surface.configure(&device, &base_config(1));
    let size_before = layer.drawableSize();
    assert_eq!(layer.maximumDrawableCount(), 2);

    // Promote 1 -> 2 (2 -> 3 drawables) via fast path without touching drawableSize.
    assert!(crate::set_metal_surface_frame_latency(&surface, 2));
    assert_eq!(layer.maximumDrawableCount(), 3);
    assert_eq!(layer.drawableSize(), size_before);
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");
    assert_eq!(metal.configured.lock().as_ref().map(|c| c.max_in_flight), Some(2));

    // Idempotent repeat stays at 3 drawables.
    assert!(crate::set_metal_surface_frame_latency(&surface, 2));
    assert_eq!(layer.maximumDrawableCount(), 3);

    // Demote 2 -> 1 (3 -> 2 drawables) once idle (0 in-flight & 0 acquired) without touching drawableSize.
    assert!(crate::set_metal_surface_frame_latency(&surface, 1));
    assert_eq!(layer.maximumDrawableCount(), 2);
    assert_eq!(layer.drawableSize(), size_before);
    assert_eq!(metal.configured.lock().as_ref().map(|c| c.max_in_flight), Some(1));

    // Clamping: 9 -> 3 drawables, 0 -> 2 drawables.
    assert!(crate::set_metal_surface_frame_latency(&surface, 9));
    assert_eq!(layer.maximumDrawableCount(), 3);
    assert_eq!(metal.configured.lock().as_ref().map(|c| c.max_in_flight), Some(2));
    assert!(crate::set_metal_surface_frame_latency(&surface, 0));
    assert_eq!(layer.maximumDrawableCount(), 2);
    assert_eq!(metal.configured.lock().as_ref().map(|c| c.max_in_flight), Some(1));

    drop(surface);
}

#[test]
fn set_metal_surface_frame_latency_refuses_demote_while_drawable_is_acquired() {
    let instance = crate::metal::instance();
    let (layer, surface) = attach_offscreen_layer(&instance);
    let adapter =
        pollster::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, _queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");

    surface.configure(&device, &base_config(2));
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");
    assert_eq!(layer.maximumDrawableCount(), 3);
    assert_eq!(metal.acquired_drawables.load(Ordering::Acquire), 0);

    // Acquiring a drawable increments `acquired_drawables` and blocks `3 -> 2` demotion.
    let frame = match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(frame)
        | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
        other => panic!("expected off-screen drawable, got {other:?}"),
    };
    assert_eq!(metal.acquired_drawables.load(Ordering::Acquire), 1);
    assert!(
        !crate::set_metal_surface_frame_latency(&surface, 1),
        "must refuse 3 -> 2 demotion while an acquired drawable is unpresented",
    );
    assert_eq!(layer.maximumDrawableCount(), 3);
    assert_eq!(metal.configured.lock().as_ref().map(|c| c.max_in_flight), Some(2));

    // Discarding/dropping the drawable releases it and decrements `acquired_drawables` back to 0.
    drop(frame);
    assert_eq!(metal.acquired_drawables.load(Ordering::Acquire), 0);
    assert!(
        crate::set_metal_surface_frame_latency(&surface, 1),
        "demotion succeeds once acquired_drawables returns to 0",
    );
    assert_eq!(layer.maximumDrawableCount(), 2);
    assert_eq!(metal.configured.lock().as_ref().map(|c| c.max_in_flight), Some(1));

    drop(surface);
}

#[test]
fn set_metal_surface_frame_latency_keeps_max_in_flight_and_layer_count_atomic() {
    let instance = crate::metal::instance();
    let (layer, surface) = attach_offscreen_layer(&instance);
    let adapter =
        pollster::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, _queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");

    surface.configure(&device, &base_config(1));
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");

    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..64 {
                let _ = crate::set_metal_surface_frame_latency(&surface, 2);
            }
        });
        s.spawn(|| {
            for _ in 0..64 {
                let _ = crate::set_metal_surface_frame_latency(&surface, 1);
            }
        });
        for _ in 0..128 {
            let _guard = metal.layer_lock.lock();
            let max_in_flight = metal
                .configured
                .lock()
                .as_ref()
                .expect("configured")
                .max_in_flight;
            assert_eq!(
                layer.maximumDrawableCount(),
                max_in_flight + 1,
                "layer maximumDrawableCount must never diverge from max_in_flight",
            );
        }
    });

    drop(surface);
}

#[test]
fn set_metal_surface_frame_latency_returns_false_for_wgpu_metal_surface() {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::METAL;
    let instance = wgpu::Instance::new(desc);
    let (layer, surface) = attach_offscreen_layer(&instance);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .expect("wgpu Metal adapter");
    let (device, _queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("wgpu Metal device");
    surface.configure(&device, &base_config(1));
    assert_eq!(layer.maximumDrawableCount(), 2);

    assert!(!crate::set_metal_surface_frame_latency(&surface, 2));
    assert_eq!(
        layer.maximumDrawableCount(),
        2,
        "wgpu Metal surface must remain untouched by native Metal fast path",
    );
    drop(surface);
}