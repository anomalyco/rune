use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{
    BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, DeviceLostReason, ErrorFilter,
    Extent3d, InstanceDescriptor, MapMode, PollType, RequestAdapterOptions, TextureDimension,
    TextureFormat, TextureUsages,
};

use super::{self as exports, util::DeviceExt as _};

#[test]
fn dx12_exports_facade_clear_timestamp_period_and_deferred_destroy() {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12");
    assert_eq!(adapter.get_info().backend, crate::types::Backend::Dx12);

    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open dx12 device");
    let (device2, _queue2) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open second dx12 device");
    assert_ne!(device.key(), device2.key());
    assert!(queue.get_timestamp_period() > 0.0);

    let tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("t"),
        size: Extent3d { width: 8, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    assert_eq!(tex.width(), 8);
    assert_eq!(tex.height(), 4);
    assert_eq!(tex.format(), TextureFormat::Rgba8Unorm);

    let buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("clear_src"),
        contents: &[0x55u8; 16],
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.clear_buffer(&buf, 4, Some(8));
    let mapped_ok = Arc::new(AtomicBool::new(false));
    let mapped_ok2 = Arc::clone(&mapped_ok);
    enc.map_buffer_on_submit(&buf, MapMode::Read, .., move |res| {
        assert!(res.is_ok());
        mapped_ok2.store(true, Ordering::Release);
    });
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll wait");
    device.poll(PollType::Poll).expect("poll map");
    assert!(mapped_ok.load(Ordering::Acquire));
    {
        let view = buf.slice(..).get_mapped_range().expect("mapped view");
        assert_eq!(&view[0..4], &[0x55; 4]);
        assert_eq!(&view[4..12], &[0x00; 8]);
        assert_eq!(&view[12..16], &[0x55; 4]);
    }
    buf.unmap();

    // ErrorScopeGuard + deferred destroy on poll.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _bad = device.create_buffer(&crate::types::BufferDescriptor {
        label: Some("zero"),
        size: 0,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let _ = rune_core::task::block_on(scope.pop());

    let lost_reason = Arc::new(Mutex::new(None::<DeviceLostReason>));
    let lr2 = Arc::clone(&lost_reason);
    device.set_device_lost_callback(Box::new(move |r, _| {
        *lr2.lock().unwrap() = Some(r);
    }));
    device.destroy();
    assert!(!device.is_lost());
    device.poll(PollType::Poll).expect("poll destroy");
    assert!(device.is_lost());
    assert_eq!(*lost_reason.lock().unwrap(), Some(DeviceLostReason::Destroyed));
}
#[test]
fn dx12_exports_offscreen_render_readback_forget_lifetime_and_abandoned_callbacks() {
    use crate::types::{
        BufferDescriptor, Color, LoadOp, Operations, StoreOp, TexelCopyBufferInfo,
        TexelCopyBufferLayout, TextureViewDescriptor,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12");
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open dx12 device");

    // 1. Abandoned encoder must NEVER fire staged `on_submitted_work_done` on an unrelated submit!
    let abandoned_fired = Arc::new(AtomicBool::new(false));
    let af2 = Arc::clone(&abandoned_fired);
    {
        let abandoned = device.create_command_encoder(&CommandEncoderDescriptor::default());
        abandoned.on_submitted_work_done(move || af2.store(true, Ordering::SeqCst));
        drop(abandoned);
    }

    // 2. Real offscreen render pass clearing to Color::BLUE using forget_lifetime() + readback!
    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt_blue"),
        size: Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rb_blue"),
        size: 64 * 4 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp: exports::RenderPass<'static> = enc
            .begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("clear_blue"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::BLUE),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        rp.set_bind_group(0, None, &[]);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
        },
        Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
    );
    let done = Arc::new(AtomicBool::new(false));
    let done2 = Arc::clone(&done);
    enc.on_submitted_work_done(move || done2.store(true, Ordering::SeqCst));
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));

    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll wait");
    device.poll(PollType::Poll).expect("poll callbacks");
    assert!(done.load(Ordering::SeqCst), "submitted work_done callback must fire");
    assert!(!abandoned_fired.load(Ordering::SeqCst), "abandoned encoder callback must NOT fire");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped blue pixels");
        for px in bytes.chunks_exact(4) {
            assert_eq!(px, &[0, 0, 255, 255], "expected blue render target clear");
        }
    }
    readback.unmap();
}
#[test]
fn dx12_exports_real_pipeline_draw_green_over_red_clear_and_active_pass_guard() {
    use crate::types::{
        BufferDescriptor, Color, ColorTargetState, ColorWrites, LoadOp, MultisampleState,
        Operations, PipelineCompilationOptions, PrimitiveState, StoreOp, TexelCopyBufferInfo,
        TexelCopyBufferLayout, TextureViewDescriptor,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12");
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open dx12 device");

    let hlsl = "
struct VsOut { float4 pos : SV_Position; };
VsOut vs_main(uint vid : SV_VertexID) {
    VsOut o;
    float2 p = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    o.pos = float4(p, 0.0, 1.0);
    return o;
}
float4 ps_main(VsOut i) : SV_Target {
    return float4(0.0, 1.0, 0.0, 1.0);
}
";
    let vs = super::resources::ShaderModule {
        raw: Some(Arc::new(
            device
                .0
                .create_shader_hlsl(Some("vs"), hlsl, "vs_main", "vs_5_1")
                .expect("compile HLSL VS"),
        )),
    };
    let ps = super::resources::ShaderModule {
        raw: Some(Arc::new(
            device
                .0
                .create_shader_hlsl(Some("ps"), hlsl, "ps_main", "ps_5_1")
                .expect("compile HLSL PS"),
        )),
    };
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("empty_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("green_tri"),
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
            module: &ps,
            entry_point: Some("ps_main"),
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

    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt_draw"),
        size: Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rb_draw"),
        size: 64 * 4 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp: exports::RenderPass<'static> = enc
            .begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("draw_green_over_red"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::RED),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        // P0-4: calling encoder command while a forget_lifetime pass is still open reports Validation!
        let scope = device.push_error_scope(ErrorFilter::Validation);
        enc.clear_buffer(&readback, 0, Some(4));
        assert!(rune_core::task::block_on(scope.pop()).is_some());

        rp.set_pipeline(&pipeline);
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
        },
        Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll draw");
    device.poll(PollType::Poll).expect("poll map");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
        let off = (2 * 64 + 32) * 4;
        assert_eq!(&bytes[off..off + 4], &[0, 255, 0, 255], "expected drawn green pixel");
    }
    readback.unmap();
}

#[test]
fn dx12_swapchain_flags_with_waitable_respects_all_policies() {
    use crate::win_com::{
        DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
        DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT,
    };

    use crate::types::{Dx12UseFrameLatencyWaitableObject, PresentMode};

    use super::super::swapchain::{
        can_resize_swapchain, mode_uses_waitable, swapchain_flags, swapchain_flags_with_waitable,
    };

    let none = DXGI_SWAP_CHAIN_FLAG(0);
    let waitable = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
    let tearing = DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;

    for mode in [PresentMode::Fifo, PresentMode::Mailbox, PresentMode::Immediate] {
        for allow_tearing in [false, true] {
            let expected_tearing =
                if allow_tearing && mode == PresentMode::Immediate { tearing } else { none };

            assert_eq!(
                swapchain_flags_with_waitable(
                    allow_tearing,
                    mode,
                    &Dx12UseFrameLatencyWaitableObject::None,
                ),
                expected_tearing,
                "None policy must omit FRAME_LATENCY_WAITABLE_OBJECT ({mode:?}, tearing={allow_tearing})",
            );
            assert_eq!(
                swapchain_flags_with_waitable(
                    allow_tearing,
                    mode,
                    &Dx12UseFrameLatencyWaitableObject::Wait,
                ),
                waitable | expected_tearing,
                "Wait policy must set FRAME_LATENCY_WAITABLE_OBJECT ({mode:?}, tearing={allow_tearing})",
            );
            assert_eq!(
                swapchain_flags_with_waitable(
                    allow_tearing,
                    mode,
                    &Dx12UseFrameLatencyWaitableObject::DontWait,
                ),
                waitable | expected_tearing,
                "DontWait policy must keep FRAME_LATENCY_WAITABLE_OBJECT for Slot ({mode:?}, tearing={allow_tearing})",
            );
            assert_eq!(
                swapchain_flags(allow_tearing, mode),
                swapchain_flags_with_waitable(
                    allow_tearing,
                    mode,
                    &Dx12UseFrameLatencyWaitableObject::Wait,
                ),
                "legacy swapchain_flags must preserve Wait default ({mode:?}, tearing={allow_tearing})",
            );
        }
    }

    // DXGI forbids adding or removing FRAME_LATENCY_WAITABLE_OBJECT via ResizeBuffers.
    let w_none = mode_uses_waitable(&Dx12UseFrameLatencyWaitableObject::None);
    let w_wait = mode_uses_waitable(&Dx12UseFrameLatencyWaitableObject::Wait);
    let w_dont_wait = mode_uses_waitable(&Dx12UseFrameLatencyWaitableObject::DontWait);
    assert!(!w_none && w_wait && w_dont_wait);
    assert!(can_resize_swapchain(false, false, w_wait, false, false, w_dont_wait));
    assert!(can_resize_swapchain(false, false, w_none, false, false, w_none));
    assert!(!can_resize_swapchain(false, false, w_wait, false, false, w_none));
    assert!(!can_resize_swapchain(false, false, w_none, false, false, w_dont_wait));
    assert!(!can_resize_swapchain(false, false, w_wait, true, false, w_wait));
    assert!(!can_resize_swapchain(false, false, w_wait, false, true, w_wait));
}

#[test]
fn dx12_wait_for_frame_latency_never_blocks_under_dont_wait_and_consumes_under_wait() {
    use core::ptr;
    use rune_win32::Win32::Foundation::{CloseHandle, HANDLE};
    use rune_win32::Win32::System::Threading::{CreateSemaphoreW, ReleaseSemaphore};
    use crate::win_com::is_invalid_handle;

    use crate::types::{
        Dx12BackendOptions, Dx12UseFrameLatencyWaitableObject, InstanceFlags,
    };

    use super::super::device::Dx12Instance;
    use super::super::swapchain::{SurfaceError, wait_for_frame_latency};

    struct SemGuard(HANDLE);
    impl Drop for SemGuard {
        fn drop(&mut self) {
            if !is_invalid_handle(self.0) {
                // SAFETY: `self.0` is an owned Win32 semaphore created by `CreateSemaphoreW`.
                unsafe { CloseHandle(self.0); }
            }
        }
    }

    let sem = SemGuard({
        // SAFETY: creates an unnamed Win32 semaphore with initial count 0 and max count 2.
        let h = unsafe { CreateSemaphoreW(ptr::null(), 0, 2, ptr::null()) };
        assert!(!h.is_null(), "create 0-count test semaphore");
        h
    });

    // 0-count semaphore: DontWait and None must return immediately without blocking or timing out.
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::DontWait, Some(sem.0), 1_000),
        Ok(())
    );
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::None, Some(sem.0), 1_000),
        Ok(())
    );
    // Wait must time out cleanly when no permit is available.
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::Wait, Some(sem.0), 5),
        Err(SurfaceError::Timeout)
    );

    // Release 1 permit: DontWait must NOT consume it, while Wait consumes it once and then times out.
    // SAFETY: `sem.0` is a live semaphore handle with max count 2 and current count 0.
    assert_ne!(unsafe { ReleaseSemaphore(sem.0, 1, ptr::null_mut()) }, 0, "release semaphore permit");
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::DontWait, Some(sem.0), 1_000),
        Ok(())
    );
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::Wait, Some(sem.0), 50),
        Ok(())
    );
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::Wait, Some(sem.0), 5),
        Err(SurfaceError::Timeout)
    );

    // Missing or invalid waitable handles are no-ops under Wait.
    assert_eq!(
        wait_for_frame_latency(&Dx12UseFrameLatencyWaitableObject::Wait, None, 5),
        Ok(())
    );
    assert_eq!(
        wait_for_frame_latency(
            &Dx12UseFrameLatencyWaitableObject::Wait,
            Some(ptr::null_mut()),
            5,
        ),
        Ok(())
    );

    // Verify Dx12Instance::new_with_options stores the requested waitable mode (when env unset).
    if rune_core::env::var("WGPU_DX12_USE_FRAME_LATENCY_WAITABLE_OBJECT").is_none() {
        let mut opts = Dx12BackendOptions::default();
        opts.latency_waitable_object = Dx12UseFrameLatencyWaitableObject::DontWait;
        if let Ok(inst) = Dx12Instance::new_with_options(InstanceFlags::empty(), &opts) {
            assert!(matches!(
                inst.waitable_mode,
                Dx12UseFrameLatencyWaitableObject::DontWait
            ));
        }
    }
}

#[test]
fn dx12_exports_instance_with_advanced_debugging_opens_warp_device() {
    use crate::types::InstanceFlags;

    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.flags = InstanceFlags::advanced_debugging();
    let instance = exports::Instance::new(desc);
    assert!(
        instance.raw_factory().is_some(),
        "DX12 instance must create a DXGI factory even when Graphics Tools is unavailable",
    );
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12 with advanced_debugging()");
    let (_device, _queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open DX12 device with advanced_debugging()");
}

#[test]
fn dx12_unfinished_encoder_drop_and_concurrent_queue_idle_wait() {
    use super::super::command::{Dx12ComputePassDescriptor, ListState};
    use super::super::device::Dx12Instance;
    use crate::types::InstanceFlags;

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_unfinished_encoder_idle_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    // Abandon an encoder whose underlying command list is already open.
    {
        let mut enc = device
            .create_command_encoder(&CommandEncoderDescriptor { label: Some("abandoned_open") })
            .expect("create command encoder");
        {
            let _pass = enc
                .begin_compute_pass(&Dx12ComputePassDescriptor::default())
                .expect("open command list via compute pass");
        }
        assert_eq!(enc.list_state(), ListState::Open);
    }

    // Exercise concurrent queue-idle waits sharing `Dx12Fence` alongside a concurrent submit.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let dev = device.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..4 {
                dev.wait_for_queue_idle().expect("concurrent wait_for_queue_idle");
            }
        }));
    }
    for _ in 0..4 {
        let enc = device
            .create_command_encoder(&CommandEncoderDescriptor::default())
            .expect("submit encoder");
        queue.submit([enc.finish().expect("finish encoder")]).expect("submit empty encoder");
    }
    for handle in handles {
        handle.join().expect("waiter thread panicked");
    }
    assert!(!device.is_lost(), "device must remain live after abandoned encoder and idle waits");
}

#[test]
fn instance_flags_with_env_parses_falsy_and_truthy_wgpu_validation() {
    use crate::types::flags::parse_env_bool;

    for empty in ["", " ", "\t\n"] {
        assert_eq!(parse_env_bool(empty), None, "expected None for {empty:?}");
    }
    for falsy in ["0", " 0 ", "false", "FALSE", "False", " false\t", "off", "OFF", "no", "NO"] {
        assert_eq!(parse_env_bool(falsy), Some(false), "expected Some(false) for {falsy:?}");
    }
    for truthy in ["1", " 1 ", "true", "TRUE", "on", "yes", "2", "enabled"] {
        assert_eq!(parse_env_bool(truthy), Some(true), "expected Some(true) for {truthy:?}");
    }
}

#[test]
fn dx12_wait_for_queue_idle_preserves_fence_serial_for_map_buffer_on_submit() {
    use super::super::device::Dx12Instance;
    use crate::types::{BufferDescriptor, InstanceFlags};

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_idle_fence_serial_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let src = device
        .create_buffer(&BufferDescriptor {
            label: Some("idle_map_src"),
            size: 16,
            usage: BufferUsages::COPY_SRC | BufferUsages::MAP_WRITE,
            mapped_at_creation: true,
        })
        .expect("create src buffer");
    {
        let mut w = src.get_mapped_range_mut(0..16).expect("map src write");
        w.fill(0xAB);
    }
    src.unmap().expect("unmap src");

    let dst = device
        .create_buffer(&BufferDescriptor {
            label: Some("idle_map_dst"),
            size: 16,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create dst buffer");

    let serial_before = device.sync.fence.last_submitted();
    let mapped = Arc::new(AtomicBool::new(false));
    let map_ok = Arc::new(AtomicBool::new(false));
    let mapped_cb = Arc::clone(&mapped);
    let map_ok_cb = Arc::clone(&map_ok);
    dst.map_buffer_on_submit(MapMode::Read, 0..16, move |res| {
        map_ok_cb.store(res.is_ok(), Ordering::Release);
        mapped_cb.store(true, Ordering::Release);
    });
    assert!(!mapped.load(Ordering::Acquire), "map_buffer_on_submit must stay pending before submit");

    device.wait_for_queue_idle().expect("wait_for_queue_idle before submit");
    assert_eq!(
        device.sync.fence.last_submitted(),
        serial_before,
        "wait_for_queue_idle must not advance the submission fence serial",
    );
    assert!(
        !mapped.load(Ordering::Acquire),
        "wait_for_queue_idle must not prematurely complete map_buffer_on_submit",
    );

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("idle_map_copy") })
        .expect("create copy encoder");
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 16).expect("record copy");
    queue
        .submit([enc.finish().expect("finish copy encoder")])
        .expect("submit must accept buffer with pending map_buffer_on_submit after idle wait");

    device.wait_for_queue_idle().expect("wait_for_queue_idle after submit");
    assert!(mapped.load(Ordering::Acquire), "map_buffer_on_submit callback must fire after submit");
    assert!(map_ok.load(Ordering::Acquire), "map_buffer_on_submit must succeed");
    {
        let r = dst.get_mapped_range(0..16).expect("read mapped dst");
        assert_eq!(&r[..], &[0xABu8; 16]);
    }
    dst.unmap().expect("unmap dst");
}

#[test]
fn dx12_surface_unconfigure_dispatches_pending_work_done_callback() {
    use core::ffi::c_void;
    use std::ptr;

    use rune_win32::Win32::Foundation::HWND;

    use super::super::device::Dx12Instance;
    use super::super::sync::{PendingMapCallback, PendingMapKind, PendingWorkCallback};
    use crate::types::{CompositeAlphaMode, InstanceFlags};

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

    struct HwndGuard(HWND);
    impl Drop for HwndGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was created by `CreateWindowExW` in this test on this thread.
            unsafe { DestroyWindow(self.0) };
        }
    }

    static CLASS: [u16; 7] =
        [b'S' as u16, b'T' as u16, b'A' as u16, b'T' as u16, b'I' as u16, b'C' as u16, 0];
    // SAFETY: built-in `"STATIC"` class, hidden popup window with no parent or menu.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            CLASS.as_ptr(),
            ptr::null(),
            WS_POPUP,
            0,
            0,
            64,
            64,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let window = HwndGuard(hwnd);

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_unconfigure_callbacks_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    // SAFETY: `surface` is declared after `window` and dropped before `DestroyWindow`.
    let surface = unsafe { instance.create_surface_for_hwnd(window.0) };
    let mut cfg = surface.get_default_config(&adapter, 64, 64).expect("default config");
    cfg.alpha_mode = CompositeAlphaMode::Opaque;
    if surface.configure(&device, &queue, &cfg).is_err() {
        return;
    }

    let enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");
    queue.submit([enc.finish().expect("finish encoder")]).expect("submit");
    let serial = device.sync.fence.last_submitted();

    let work_fired = Arc::new(AtomicBool::new(false));
    let work_cb = Arc::clone(&work_fired);
    device.sync.push_work_callback(PendingWorkCallback {
        submission: serial,
        callback: Box::new(move || work_cb.store(true, Ordering::Release)),
    });
    let map_fired = Arc::new(AtomicBool::new(false));
    let map_cb = Arc::clone(&map_fired);
    device.sync.push_map_callback(PendingMapCallback {
        submission: serial,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            map_cb.store(true, Ordering::Release);
        })),
    });

    assert!(!work_fired.load(Ordering::Acquire));
    assert!(!map_fired.load(Ordering::Acquire));
    surface.unconfigure();
    assert!(work_fired.load(Ordering::Acquire), "unconfigure must invoke reaped work callbacks");
    assert!(map_fired.load(Ordering::Acquire), "unconfigure must invoke reaped map callbacks");
    drop(surface);
    drop(window);
}

#[test]
fn dx12_exports_queue_submit_reports_errors_and_device_loss_to_error_hub() {
    use super::super::sync::{PendingMapCallback, PendingMapKind};
    use crate::types::{BufferDescriptor, Error, SubmissionIndex};

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12");
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open dx12 device");

    assert!(
        Arc::ptr_eq(&device.0.error_hub, &queue.0.sync.error_hub),
        "Dx12Device and Dx12SyncState must share the same ErrorHub",
    );
    assert!(core::ptr::eq(queue.0.error_hub(), device.0.error_hub.as_ref()));

    let mapped_src = device.create_buffer(&BufferDescriptor {
        label: Some("submit_err_mapped_src"),
        size: 16,
        usage: BufferUsages::COPY_SRC | BufferUsages::MAP_WRITE,
        mapped_at_creation: true,
    });
    let dst = device.create_buffer(&BufferDescriptor {
        label: Some("submit_err_dst"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    // 1. Validation error from Queue::submit is captured by ErrorScope and bumps error_gen.
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&mapped_src, 0, &dst, 0, 16);
    let cb = enc.finish();

    let gen_before = device.error_gen();
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let idx = queue.submit([cb]);
    assert_eq!(idx, SubmissionIndex::new(0));
    let captured = rune_core::task::block_on(scope.pop());
    match captured {
        Some(Error::Validation { description, .. }) => {
            assert!(
                description.contains("mapped buffer"),
                "unexpected submit validation message: {description}",
            );
        }
        other => panic!("expected validation error captured from Queue::submit, got {other:?}"),
    }
    assert_eq!(device.error_gen(), gen_before + 1);

    // 2. Uncaptured Queue::submit error dispatches to Device::on_uncaptured_error.
    let uncaptured = Arc::new(Mutex::new(None::<String>));
    let u2 = Arc::clone(&uncaptured);
    device.on_uncaptured_error(Arc::new(move |err| {
        *u2.lock().unwrap() = Some(err.to_string());
    }));

    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_buffer_to_buffer(&mapped_src, 0, &dst, 0, 16);
    let cb2 = enc2.finish();
    assert_eq!(queue.submit([cb2]), SubmissionIndex::new(0));
    let uncaptured_msg = uncaptured
        .lock()
        .unwrap()
        .take()
        .expect("uncaptured Queue::submit error must invoke on_uncaptured_error");
    assert!(
        uncaptured_msg.contains("mapped buffer"),
        "unexpected uncaptured submit error: {uncaptured_msg}",
    );
    assert_eq!(device.error_gen(), gen_before + 2);

    // 3. Device-lost error from Queue::submit marks ErrorHub lost, fires callback, and fails maps.
    let (lost_dev, lost_queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open second dx12 device");
    let lost_event = Arc::new(Mutex::new(None::<(DeviceLostReason, String)>));
    let le2 = Arc::clone(&lost_event);
    lost_dev.set_device_lost_callback(Box::new(move |reason, msg| {
        *le2.lock().unwrap() = Some((reason, msg));
    }));
    let map_failed = Arc::new(AtomicBool::new(false));
    let mf2 = Arc::clone(&map_failed);
    lost_dev.0.sync.push_map_callback(PendingMapCallback {
        submission: 1,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            if res.is_err() {
                mf2.store(true, Ordering::Release);
            }
        })),
    });

    lost_dev.0.sync.removed.store(true, Ordering::Release);
    assert_eq!(lost_queue.submit([]), SubmissionIndex::new(0));
    assert!(lost_dev.0.error_hub.is_lost(), "Queue::submit loss must mark ErrorHub lost");
    assert!(map_failed.load(Ordering::Acquire), "Queue::submit loss must fail pending map callbacks");
    let (reason, msg) = lost_event
        .lock()
        .unwrap()
        .take()
        .expect("Queue::submit loss must invoke device-lost callback");
    assert_eq!(reason, DeviceLostReason::Unknown);
    assert!(msg.contains("Queue::submit"), "expected Queue::submit context in lost msg: {msg}");
}

fn open_warp_device() -> (exports::Device, exports::Queue) {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12");
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
        .expect("open dx12 device")
}

#[test]
fn dx12_upload_ring_retains_capacity_and_fifo_order() {
    let (device, _queue) = open_warp_device();
    let (ring, raw) = (super::super::upload::UploadRing::new(), &device.0.raw);
    for serial in [5u64, 2, 4] {
        drop(ring.alloc_upload_slice(raw, 64, 16).expect("alloc slab"));
        ring.seal_active_serial(serial);
    }
    let (active_cap, in_flight_cap, active_s, in_flight_s) = ring.queue_state_for_test();
    assert!(active_cap > 0 && in_flight_cap >= 3 && active_s.is_empty());
    assert_eq!(in_flight_s, [5, 2, 4]);

    ring.retire_up_to(2);
    let (ac2, ic2, _, inf2) = ring.queue_state_for_test();
    assert_eq!((ac2, ic2), (active_cap, in_flight_cap));
    assert_eq!(inf2, [5, 4]);

    for serial in 6..=10u64 {
        let pinned = ring.alloc_upload_slice(raw, 64, 16).expect("alloc pinned");
        ring.seal_active_serial(serial);
        ring.retire_up_to(serial);
        let (ac_mid, ic_mid, act_mid, inf_mid) = ring.queue_state_for_test();
        assert_eq!((ac_mid, ic_mid), (active_cap, in_flight_cap));
        assert!(act_mid == [serial] && inf_mid.is_empty());
        drop(pinned);
        ring.retire_up_to(serial);
        let (ac, ic, act, inf) = ring.queue_state_for_test();
        assert!((ac, ic) == (active_cap, in_flight_cap) && act.is_empty() && inf.is_empty());
    }
    assert_eq!((ring.stats().recycled_slabs, ring.stats().total_map_calls), (3, 3));

    drop(ring.alloc_upload_slice(raw, 2 * 1024 * 1024 + 256, 256).expect("transient slab"));
    ring.seal_active_serial(11);
    ring.retire_up_to(11);
    let (ac_t, ic_t, _, _) = ring.queue_state_for_test();
    assert_eq!((ac_t, ic_t, ring.stats().recycled_slabs), (active_cap, in_flight_cap, 3));

    drop(ring.alloc_upload_slice(raw, 64, 16).expect("unsealed slab"));
    ring.retire_up_to(u64::MAX);
    assert_eq!(ring.queue_state_for_test().2, [0]);
}

#[test]
fn dx12_exports_inline_bind_group_view_table_and_pipeline_layout() {
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, ShaderStages,
    };
    for n in 0..=16usize {
        let mut buf = rune_alloc::SmallBuf::<usize, 12>::with_capacity(n);
        for i in 0..n { buf.push(i); }
        assert_eq!(buf.spilled(), n > 12);
        let got: Vec<usize> = buf.with_slice(|s| s.to_vec());
        assert!(got.iter().copied().eq(0..n));
    }

    let (device, _queue) = open_warp_device();
    let ubo = device.create_buffer(&BufferDescriptor {
        label: Some("inline_ubo"), size: 256, usage: BufferUsages::UNIFORM, mapped_at_creation: false,
    });
    let (base_alloc, err_before) = (device.0.heaps.stats().general_allocated, device.error_gen());
    for n in [0u32, 1, 7, 12, 16] {
        let layout_entries: Vec<_> = (0..n).map(|i| BindGroupLayoutEntry {
            binding: i,
            visibility: if i < 8 { ShaderStages::VERTEX } else { ShaderStages::FRAGMENT },
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None,
            },
            count: None,
        }).collect();
        let entries: Vec<_> = (0..n)
            .map(|i| exports::BindGroupEntry { binding: i, resource: ubo.as_entire_binding() })
            .collect();
        let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
            label: None, entries: &layout_entries,
        });
        let bg = device.create_bind_group(&exports::BindGroupDescriptor {
            label: None, layout: &bgl, entries: &entries,
        });
        let raw_bg = bg.raw.as_ref().expect("valid bind group");
        assert_eq!(raw_bg.view_table.map(|h| h.count), (n > 0).then_some(n));
        assert_eq!(device.0.heaps.stats().general_allocated, base_alloc + n);
        drop(bg);
        assert_eq!(device.0.heaps.stats().general_allocated, base_alloc);
    }
    assert_eq!(device.0.heaps.stage.lock().unwrap().capacity(), 0);
    assert_eq!(device.error_gen(), err_before);

    let bgl0 = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor { label: None, entries: &[] });
    let pl0 = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[], immediate_size: 0 });
    let pl4 = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl0); 4], immediate_size: 0 });
    assert!(pl0.raw.is_some() && pl4.raw.is_some());
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let pl5 = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl0); 5], immediate_size: 0 });
    assert!(pl5.raw.is_none() && rune_core::task::block_on(scope.pop()).is_some());
}
