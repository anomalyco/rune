//! Tests for fast-path `CAMetalLayer.maximumDrawableCount` / `max_in_flight` updates on
//! `MetalSurface` without running a full `Surface::configure`.

#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLDevice, MTLEvent, MTLSharedEvent};
use objc2_quartz_core::CAMetalLayer;

use super::{MetalSurface, Obj};

fn attach_offscreen_layer(
    instance: &wgpu::Instance,
) -> (Retained<CAMetalLayer>, wgpu::Surface<'static>) {
    let layer = CAMetalLayer::new();
    // SAFETY: `layer` is returned alongside `surface` and callers drop `surface` first.
    let surface = unsafe {
        crate::create_metal_surface_from_layer(instance, Retained::as_ptr(&layer).cast_mut().cast())
    }
    .expect("MetalSurface");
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
        rune_core::task::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, _queue) =
        rune_core::task::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");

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
        rune_core::task::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, _queue) =
        rune_core::task::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");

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
        rune_core::task::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, _queue) =
        rune_core::task::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");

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
    let adapter = rune_core::task::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .expect("wgpu Metal adapter");
    let (device, _queue) =
        rune_core::task::block_on(adapter.request_device(&Default::default())).expect("wgpu Metal device");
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

struct SignalOnDrop(Obj<dyn MTLSharedEvent>);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        self.0.setSignaledValue(1);
    }
}

fn acquire_ok(surface: &wgpu::Surface<'_>) -> wgpu::SurfaceTexture {
    match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
        other => panic!("expected drawable acquisition to succeed, got {other:?}"),
    }
}

fn submit_and_present_frame(
    frame: wgpu::SurfaceTexture,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    wait_gate: Option<&SignalOnDrop>,
    wait_after_pass: bool,
) {
    let view = frame.texture.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    if !wait_after_pass
        && let Some(gate) = wait_gate
    {
        let ev = ProtocolObject::<dyn MTLEvent>::from_ref(&*gate.0);
        assert!(crate::metal::wait_for_event(&mut enc, ev, 1));
    }
    {
        let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    if wait_after_pass
        && let Some(gate) = wait_gate
    {
        let ev = ProtocolObject::<dyn MTLEvent>::from_ref(&*gate.0);
        assert!(crate::metal::wait_for_event(&mut enc, ev, 1));
    }
    queue.submit([enc.finish()]);
    queue.present(frame);
}

fn configured_surface_at_latency_two() -> (
    wgpu::Instance,
    Retained<CAMetalLayer>,
    wgpu::Surface<'static>,
    wgpu::Device,
    wgpu::Queue,
) {
    let instance = crate::metal::instance();
    let (layer, surface) = attach_offscreen_layer(&instance);
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");
    surface.configure(&device, &base_config(2));
    (instance, layer, surface, device, queue)
}

#[test]
fn transactional_acquire_drains_single_in_flight_async_frame_at_latency_two() {
    let (_instance, layer, surface, device, queue) = configured_surface_at_latency_two();
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");
    let shared = metal
        .configured
        .lock()
        .as_ref()
        .expect("configured")
        .shared
        .clone();

    let gate = SignalOnDrop(
        crate::metal::raw_device(&device)
            .expect("Metal device")
            .newSharedEvent()
            .expect("MTLSharedEvent"),
    );
    let async_frame = acquire_ok(&surface);
    submit_and_present_frame(async_frame, &device, &queue, Some(&gate), false);
    assert!(shared.oldest_in_flight_surface(metal.id).is_some());

    // Flip to transactional while 1 async frame is still unretired (< max_in_flight = 2).
    layer.setPresentsWithTransaction(true);
    let released = Arc::new(AtomicBool::new(false));
    let released_bg = Arc::clone(&released);
    let gate_bg = gate.0.clone();
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        released_bg.store(true, Ordering::Release);
        gate_bg.setSignaledValue(1);
    });

    let tx_frame = acquire_ok(&surface);
    assert!(
        released.load(Ordering::Acquire),
        "transactional acquire must drain the single in-flight async frame before acquiring",
    );
    assert!(
        shared.oldest_in_flight_surface(metal.id).is_none(),
        "in-flight async frame must be retired before transactional acquire returns",
    );
    submit_and_present_frame(tx_frame, &device, &queue, None, false);
    signaler.join().expect("signaler thread");

    layer.setPresentsWithTransaction(false);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll to idle");
    drop(surface);
}

#[test]
fn transactional_acquire_drains_two_in_flight_async_frames_at_latency_two() {
    let (_instance, layer, surface, device, queue) = configured_surface_at_latency_two();
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");
    let shared = metal
        .configured
        .lock()
        .as_ref()
        .expect("configured")
        .shared
        .clone();

    let raw = crate::metal::raw_device(&device).expect("Metal device");
    let gate1 = SignalOnDrop(raw.newSharedEvent().expect("MTLSharedEvent 1"));
    let gate2 = SignalOnDrop(raw.newSharedEvent().expect("MTLSharedEvent 2"));

    let f1 = acquire_ok(&surface);
    submit_and_present_frame(f1, &device, &queue, Some(&gate1), false);
    let f2 = acquire_ok(&surface);
    submit_and_present_frame(f2, &device, &queue, Some(&gate2), false);

    // Flip to transactional with 2 async frames in flight; releasing only frame 1 must not unblock.
    layer.setPresentsWithTransaction(true);
    let second_released = Arc::new(AtomicBool::new(false));
    let second_released_bg = Arc::clone(&second_released);
    let gate1_bg = gate1.0.clone();
    let gate2_bg = gate2.0.clone();
    let signaler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        gate1_bg.setSignaledValue(1);
        std::thread::sleep(Duration::from_millis(40));
        second_released_bg.store(true, Ordering::Release);
        gate2_bg.setSignaledValue(1);
    });

    let tx_frame = acquire_ok(&surface);
    assert!(
        second_released.load(Ordering::Acquire),
        "transactional acquire must drain BOTH in-flight async frames, not just the oldest",
    );
    assert!(
        shared.oldest_in_flight_surface(metal.id).is_none(),
        "both async frames must be retired before transactional acquire returns",
    );
    submit_and_present_frame(tx_frame, &device, &queue, None, false);
    signaler.join().expect("signaler thread");

    layer.setPresentsWithTransaction(false);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll to idle");
    drop(surface);
}

#[test]
fn transactional_steady_state_pipelines_frame_two_without_waiting_on_frame_one() {
    let (_instance, layer, surface, device, queue) = configured_surface_at_latency_two();
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");
    let shared = metal
        .configured
        .lock()
        .as_ref()
        .expect("configured")
        .shared
        .clone();

    layer.setPresentsWithTransaction(true);
    let gate = SignalOnDrop(
        crate::metal::raw_device(&device)
            .expect("Metal device")
            .newSharedEvent()
            .expect("MTLSharedEvent"),
    );

    // Wait after the render pass so Metal schedules Frame 1 immediately (`waitUntilScheduled`
    // returns cleanly) while keeping Frame 1 unretired until `gate` signals.
    let f1 = acquire_ok(&surface);
    submit_and_present_frame(f1, &device, &queue, Some(&gate), true);
    assert!(
        shared.oldest_in_flight_surface(metal.id).is_some(),
        "transactional Frame 1 must still be in flight",
    );

    // With 0 async frames and 1 transactional frame in flight under max_in_flight = 2,
    // Frame 2 must acquire promptly without blocking on Frame 1.
    let (done_tx, done_rx) = mpsc::channel();
    let f2 = std::thread::scope(|s| {
        let handle = s.spawn(|| {
            let frame = acquire_ok(&surface);
            if done_tx.send(()).is_err() {}
            frame
        });
        done_rx
            .recv_timeout(Duration::from_millis(250))
            .expect("steady-state transactional Frame 2 must not block on transactional Frame 1");
        handle.join().expect("acquire thread")
    });
    assert!(
        shared.oldest_in_flight_surface(metal.id).is_some(),
        "Frame 1 must still be in flight while Frame 2 is pipelined",
    );

    gate.0.setSignaledValue(1);
    submit_and_present_frame(f2, &device, &queue, None, false);
    layer.setPresentsWithTransaction(false);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll to idle");
    drop(surface);
}

#[test]
fn transactional_acquire_timeout_reports_slot_busy_arms_wake_and_recovers() {
    let (_instance, layer, surface, device, queue) = configured_surface_at_latency_two();
    let metal = surface
        .as_custom::<MetalSurface>()
        .expect("native MetalSurface");
    let shared = metal
        .configured
        .lock()
        .as_ref()
        .expect("configured")
        .shared
        .clone();

    let (wake_tx, wake_rx) = mpsc::channel();
    assert!(crate::metal::set_frame_slot_wake(
        &surface,
        Some(Arc::new(move || {
            if wake_tx.send(()).is_err() {}
        })),
    ));

    let gate = SignalOnDrop(
        crate::metal::raw_device(&device)
            .expect("Metal device")
            .newSharedEvent()
            .expect("MTLSharedEvent"),
    );
    let async_frame = acquire_ok(&surface);
    submit_and_present_frame(async_frame, &device, &queue, Some(&gate), false);
    assert!(shared.oldest_in_flight_surface(metal.id).is_some());

    // Switch to transactional while the async frame stays parked past the 1,000 ms drain budget.
    layer.setPresentsWithTransaction(true);
    let timed_out = surface.get_current_texture();
    assert!(
        matches!(timed_out, wgpu::CurrentSurfaceTexture::Timeout),
        "transactional acquire must return Timeout when an async frame misses the drain deadline",
    );
    drop(timed_out);
    assert_eq!(
        crate::metal::take_frame_timeout_reason(&surface),
        Some(crate::MetalTimeoutReason::SlotBusy),
        "transactional drain timeout must attribute Timeout to SlotBusy",
    );
    assert_eq!(
        crate::metal::take_frame_timeout_reason(&surface),
        None,
        "timeout reason clears on read",
    );
    assert!(
        wake_rx.try_recv().is_err(),
        "pace wake must not fire while the async frame is still parked on the GPU",
    );

    // Releasing the parked async frame retires it off-thread and fires the armed pace wake.
    gate.0.setSignaledValue(1);
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("armed pace wake must fire once the stalled async frame retires");

    // Subsequent transactional acquire succeeds cleanly with zero stale async frames remaining.
    let tx_frame = acquire_ok(&surface);
    assert_eq!(crate::metal::take_frame_timeout_reason(&surface), None);
    assert!(
        shared.oldest_in_flight_surface(metal.id).is_none(),
        "stalled async frame must be retired before transactional reacquire succeeds",
    );
    submit_and_present_frame(tx_frame, &device, &queue, None, false);

    assert!(crate::metal::set_frame_slot_wake(&surface, None));
    layer.setPresentsWithTransaction(false);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll to idle");
    drop(surface);
}
