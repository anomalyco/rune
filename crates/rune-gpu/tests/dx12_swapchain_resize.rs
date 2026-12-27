//! Windows DX12 / WARP integration tests for swapchain resize, recreation, and drop right after
//! `SurfaceTexture::present()` without an intervening `device.poll()` (`#8165`).
//!
//! Run on Windows with:
//! `cargo test -p rune-gpu --test dx12_swapchain_resize`

#![cfg(all(target_os = "windows", feature = "dx12-backend", not(feature = "test-gpu-noop")))]
#![allow(unsafe_code)]

use core::ffi::c_void;
use core::num::NonZeroIsize;
use std::ptr;

use raw_window_handle::{RawWindowHandle, Win32WindowHandle};
use rune_win32::Win32::Foundation::{HWND, RECT};

use rune_gpu::dx12::exports::{
    Adapter, CurrentSurfaceTexture, Device, Instance, Queue, RenderPassColorAttachment,
    RenderPassDescriptor, Surface,
};
use rune_gpu::types::{
    BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, CompositeAlphaMode,
    DeviceDescriptor, Dx12UseFrameLatencyWaitableObject, ErrorFilter, InstanceDescriptor,
    InstanceFlags, LoadOp, Operations, RequestAdapterOptions, StoreOp, SubmissionIndex,
    SurfaceTargetUnsafe, TextureTransition, TextureUses, TextureViewDescriptor,
};

const WS_POPUP: u32 = 0x8000_0000;

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: HWND,
        h_menu: *mut c_void,
        h_instance: *mut c_void,
        lp_param: *const c_void,
    ) -> HWND;
    fn DestroyWindow(h_wnd: HWND) -> i32;
}

/// Hidden `STATIC` popup window destroyed on drop so test surfaces always outlive their target
/// while declared in reverse drop order.
struct HiddenWindow(HWND);

impl HiddenWindow {
    fn new(width: i32, height: i32) -> Option<Self> {
        static CLASS: [u16; 7] =
            [b'S' as u16, b'T' as u16, b'A' as u16, b'T' as u16, b'I' as u16, b'C' as u16, 0];
        // SAFETY: built-in `"STATIC"` window class with no parent, menu, or `WS_VISIBLE` flag.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                CLASS.as_ptr(),
                ptr::null(),
                WS_POPUP,
                0,
                0,
                width,
                height,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if hwnd.is_null() { None } else { Some(Self(hwnd)) }
    }

    fn raw_window_handle(&self) -> RawWindowHandle {
        let nz = NonZeroIsize::new(self.0 as isize).expect("HiddenWindow holds a non-null HWND");
        RawWindowHandle::Win32(Win32WindowHandle::new(nz))
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `CreateWindowExW` in `HiddenWindow::new` on this thread.
        unsafe { DestroyWindow(self.0) };
    }
}

fn open_warp_dont_wait() -> Option<(Instance, Adapter, Device, Queue)> {
    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.flags = InstanceFlags::debugging();
    desc.backend_options.dx12.latency_waitable_object =
        Dx12UseFrameLatencyWaitableObject::DontWait;
    let instance = Instance::new(desc);
    instance.raw_factory()?;
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .ok()?;
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        label: Some("dx12_swapchain_resize_warp"),
        ..Default::default()
    }))
    .ok()?;
    Some((instance, adapter, device, queue))
}

fn create_surface(instance: &Instance, window: &HiddenWindow) -> Surface<'static> {
    // SAFETY: callers drop the returned `Surface` strictly before `window`.
    unsafe {
        instance.create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: None,
            raw_window_handle: window.raw_window_handle(),
        })
    }
    .expect("create DX12 surface for hidden HWND")
}

fn render_and_present(device: &Device, queue: &Queue, surface: &Surface<'_>, color: Color) {
    let frame = match surface.get_current_texture() {
        CurrentSurfaceTexture::Success(f) | CurrentSurfaceTexture::Suboptimal(f) => f,
        other => panic!("unexpected get_current_texture outcome: {other:?}"),
    };
    let view = frame.texture.create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor {
        label: Some("dx12_resize_clear"),
    });
    {
        let _pass = enc.begin_render_pass(&RenderPassDescriptor {
            label: Some("dx12_resize_clear_pass"),
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations {
                    load: LoadOp::Clear(color),
                    store: StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    queue.submit([enc.finish()]);
    drop(view);
    frame.present();
}

#[test]
fn dx12_warp_present_then_immediate_resize_buffers_and_drop_has_zero_corruption() {
    let Some((instance, adapter, device, queue)) = open_warp_dont_wait() else {
        return;
    };
    let Some(window) = HiddenWindow::new(320, 240) else {
        return;
    };
    let surface = create_surface(&instance, &window);
    let mut config = surface
        .get_default_config(&adapter, 320, 240)
        .expect("default DX12 surface config");
    config.alpha_mode = CompositeAlphaMode::Opaque;

    let val_scope = device.push_error_scope(ErrorFilter::Validation);
    let int_scope = device.push_error_scope(ErrorFilter::Internal);
    let err_before = device.error_gen();

    surface.configure(&device, &config);
    let h0 = surface.waitable_handle();
    assert!(h0.is_some(), "DontWait surface must expose a frame-latency waitable handle");
    assert_eq!(device.error_gen(), err_before, "initial configure recorded a device error");

    render_and_present(&device, &queue, &surface, Color::BLUE);

    let sizes = [
        (640, 360),
        (512, 384),
        (800, 600),
        (320, 240),
        (1024, 576),
        (256, 256),
        (768, 432),
        (480, 360),
    ];
    for (idx, (width, height)) in sizes.into_iter().enumerate() {
        config.width = width;
        config.height = height;
        // Zero intervening `device.poll()`: `configure` must fence `Present1` and reap the
        // retained `"dx12_present"` backbuffer reference before `ResizeBuffers`.
        surface.configure(&device, &config);
        assert_eq!(
            surface.waitable_handle(),
            h0,
            "ResizeExisting cycle {idx} ({width}x{height}) must preserve the waitable handle",
        );
        assert_eq!(
            device.error_gen(),
            err_before,
            "ResizeExisting cycle {idx} ({width}x{height}) recorded a device error",
        );
        let shade = (idx as f64 + 1.0) / (sizes.len() as f64 + 1.0);
        render_and_present(
            &device,
            &queue,
            &surface,
            Color { r: shade, g: 1.0 - shade, b: 0.25, a: 1.0 },
        );
    }

    // Drop the surface immediately after the final `present()` with no `device.poll()`.
    drop(surface);
    drop(window);

    assert!(rune_core::task::block_on(int_scope.pop()).is_none(), "unexpected internal error");
    assert!(rune_core::task::block_on(val_scope.pop()).is_none(), "unexpected validation error");
    assert_eq!(device.error_gen(), err_before, "drop after present recorded a device error");
    assert!(!device.is_lost(), "device must stay live across immediate resize and drop");
}

#[test]
fn dx12_warp_reconfigure_create_fresh_after_present_drains_old_backbuffers() {
    let Some((instance, adapter, device, queue)) = open_warp_dont_wait() else {
        return;
    };
    let Some(window) = HiddenWindow::new(320, 240) else {
        return;
    };
    let surface = create_surface(&instance, &window);
    let caps = surface.get_capabilities(&adapter);
    if !caps.alpha_modes.contains(&CompositeAlphaMode::PreMultiplied) {
        drop(surface);
        drop(window);
        return;
    }

    let mut config = surface
        .get_default_config(&adapter, 320, 240)
        .expect("default DX12 surface config");
    config.alpha_mode = CompositeAlphaMode::Opaque;

    let int_scope = device.push_error_scope(ErrorFilter::Internal);
    surface.configure(&device, &config);
    render_and_present(&device, &queue, &surface, Color::RED);

    // Switch Opaque -> PreMultiplied immediately after `present()` (`CreateFresh` via DComp).
    let dcomp_scope = device.push_error_scope(ErrorFilter::Validation);
    config.alpha_mode = CompositeAlphaMode::PreMultiplied;
    surface.configure(&device, &config);
    if let Some(err) = rune_core::task::block_on(dcomp_scope.pop()) {
        // Headless Windows runners without DirectComposition cannot bind a composition swapchain.
        let msg = err.to_string();
        assert!(
            msg.contains("DComposition")
                || msg.contains("dcomp.dll")
                || msg.contains("CreateSwapChainForComposition"),
            "unexpected error switching Opaque -> PreMultiplied: {msg}",
        );
        drop(surface);
        drop(window);
        let _ = rune_core::task::block_on(int_scope.pop());
        return;
    }
    assert!(surface.swap_chain().is_some(), "PreMultiplied configure must create a swapchain");
    render_and_present(&device, &queue, &surface, Color::GREEN);

    // Switch PreMultiplied -> Opaque immediately after `present()` (`CreateFresh` back to HWND).
    let opaque_scope = device.push_error_scope(ErrorFilter::Validation);
    config.alpha_mode = CompositeAlphaMode::Opaque;
    config.width = 400;
    config.height = 300;
    surface.configure(&device, &config);
    assert_eq!(
        rune_core::task::block_on(opaque_scope.pop()).map(|e| e.to_string()),
        None,
        "switching PreMultiplied -> Opaque must drain and release the old swapchain cleanly",
    );
    assert!(surface.swap_chain().is_some(), "Opaque reconfigure must create a swapchain");
    render_and_present(&device, &queue, &surface, Color::BLUE);

    drop(surface);
    drop(window);

    assert_eq!(
        rune_core::task::block_on(int_scope.pop()).map(|e| e.to_string()),
        None,
        "unexpected internal error during CreateFresh reconfigure",
    );
    assert!(!device.is_lost(), "device must stay live across CreateFresh reconfigure");
}

#[test]
fn dx12_warp_present_skips_second_submit_when_pretransitioned_and_falls_back_otherwise() {
    let Some((instance, adapter, device, queue)) = open_warp_dont_wait() else {
        return;
    };
    let Some(window) = HiddenWindow::new(128, 128) else {
        return;
    };
    let surface = create_surface(&instance, &window);
    let mut config = surface
        .get_default_config(&adapter, 128, 128)
        .expect("default DX12 surface config");
    config.alpha_mode = CompositeAlphaMode::Opaque;

    let val_scope = device.push_error_scope(ErrorFilter::Validation);
    let int_scope = device.push_error_scope(ErrorFilter::Internal);
    let err_before = device.error_gen();
    surface.configure(&device, &config);

    let acquire = || match surface.get_current_texture() {
        CurrentSurfaceTexture::Success(f) | CurrentSurfaceTexture::Suboptimal(f) => f,
        other => panic!("unexpected get_current_texture outcome: {other:?}"),
    };
    let draw = |frame: &rune_gpu::dx12::exports::SurfaceTexture, pretransition: bool| {
        let view = frame.texture.create_view(&TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor {
            label: Some("dx12_present_fold"),
        });
        {
            let _pass = enc.begin_render_pass(&RenderPassDescriptor {
                label: Some("dx12_present_fold_pass"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLUE), store: StoreOp::Store },
                })],
                ..Default::default()
            });
        }
        if pretransition {
            enc.transition_resources(
                core::iter::empty(),
                core::iter::once(TextureTransition {
                    texture: &frame.texture,
                    selector: None,
                    state: TextureUses::PRESENT,
                }),
            );
        }
        queue.submit([enc.finish()])
    };

    // 1. Pre-transitioned full present: skips the fallback submit.
    let f1 = acquire();
    assert_eq!(draw(&f1, true), SubmissionIndex::new(1));
    f1.present();
    assert_eq!(queue.submit([]), SubmissionIndex::new(2));

    // 2. Untransitioned present: emits the fallback `dx12_present` submit (serial 4).
    let f2 = acquire();
    assert_eq!(draw(&f2, false), SubmissionIndex::new(3));
    f2.present();
    assert_eq!(queue.submit([]), SubmissionIndex::new(5));

    // 3. Pre-transitioned present with a pending staged write: flushes via fallback (serial 7).
    let dst = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 64,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let f3 = acquire();
    assert_eq!(draw(&f3, true), SubmissionIndex::new(6));
    queue.write_buffer(&dst, 0, &[1, 2, 3, 4]);
    f3.present();
    assert_eq!(queue.submit([]), SubmissionIndex::new(8));

    // 4. Untouched already-PRESENT frame with dirty rects (after initial full present): no submit.
    let f4 = acquire();
    surface.set_present_rects(&[RECT { left: 0, top: 0, right: 16, bottom: 16 }]);
    f4.present();
    assert_eq!(queue.submit([]), SubmissionIndex::new(9));

    drop((dst, surface, window));
    assert_eq!(rune_core::task::block_on(int_scope.pop()).map(|e| e.to_string()), None);
    assert_eq!(rune_core::task::block_on(val_scope.pop()).map(|e| e.to_string()), None);
    assert_eq!(device.error_gen(), err_before);
}
