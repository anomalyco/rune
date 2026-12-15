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
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    })) else {
        return;
    };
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
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    })) else {
        return;
    };
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open dx12 device");

    // 1. Abandoned encoder must NEVER fire staged `on_submitted_work_done` on an unrelated submit!
    let abandoned_fired = Arc::new(AtomicBool::new(false));
    let af2 = Arc::clone(&abandoned_fired);
    {
        let mut abandoned = device.create_command_encoder(&CommandEncoderDescriptor::default());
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
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    })) else {
        return;
    };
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
        raw: Some(
            device
                .0
                .create_shader_hlsl(Some("vs"), hlsl, "vs_main", "vs_5_1")
                .expect("compile HLSL VS"),
        ),
    };
    let ps = super::resources::ShaderModule {
        raw: Some(
            device
                .0
                .create_shader_hlsl(Some("ps"), hlsl, "ps_main", "ps_5_1")
                .expect("compile HLSL PS"),
        ),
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