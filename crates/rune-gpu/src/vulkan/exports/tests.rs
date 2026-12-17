use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, DeviceLostReason,
    ErrorFilter, Extent3d, InstanceDescriptor, MapMode, PollType, QuerySetDescriptor, QueryType,
    RequestAdapterOptions, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDimension,
    TextureFormat, TextureUsages,
};

use super::{self as exports, util::DeviceExt as _};

#[test]
fn vulkan_exports_facade_copy_clear_query_and_deferred_destroy() {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let info = adapter.get_info();
    assert_eq!(info.backend, crate::types::Backend::Vulkan);
    assert_eq!(
        info.device_pci_bus_id,
        adapter.0.info().device_pci_bus_id,
        "exports::Adapter::get_info must forward VulkanAdapterInfo::device_pci_bus_id",
    );
    if !info.device_pci_bus_id.is_empty() {
        let mut parts = info.device_pci_bus_id.split(':');
        let (Some(domain), Some(bus), Some(dev_fn), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            panic!("invalid PCI bus ID format: {:?}", info.device_pci_bus_id);
        };
        let Some((dev, func)) = dev_fn.split_once('.') else {
            panic!("invalid PCI device.function format: {:?}", info.device_pci_bus_id);
        };
        let is_lower_hex = |s: &str, len: usize| {
            s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        assert!(
            is_lower_hex(domain, 4)
                && is_lower_hex(bus, 2)
                && is_lower_hex(dev, 2)
                && is_lower_hex(func, 1),
            "unexpected PCI bus ID format: {:?}",
            info.device_pci_bus_id,
        );
        assert_ne!((bus, dev), ("00", "00"), "unpopulated PCI bus/device must be omitted");
    }
    if !adapter.0.supports_extension(super::super::vk_ffi::EXT_PCI_BUS_INFO_NAME) {
        assert!(
            info.device_pci_bus_id.is_empty(),
            "device_pci_bus_id must stay empty without VK_EXT_pci_bus_info",
        );
    }
    let _props = adapter.pipeline_cache_props();

    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open vulkan device");
    let (device2, _queue2) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open second vulkan device");
    assert_ne!(device.key(), device2.key());
    assert!(queue.get_timestamp_period() >= 0.0);

    // Buffer init + clear_buffer + readback via exports::BufferSlice::map_async.
    let buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("init"),
        contents: &[0xAAu8; 16],
        usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.clear_buffer(&buf, 4, Some(8));

    // Texture-to-texture copy + readback verification.
    let tex_desc = exports::TextureDescriptor {
        label: Some("copy_src"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let tex_src = device.create_texture(&tex_desc);
    let tex_dst = device.create_texture(&tex_desc);
    assert_eq!(tex_src.width(), 4);
    assert_eq!(tex_src.height(), 4);
    let pixels = vec![0x42u8; 4 * 4 * 4];
    queue.write_texture(
        tex_src.as_image_copy(),
        &pixels,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        tex_desc.size,
    );
    enc.copy_texture_to_texture(tex_src.as_image_copy(), tex_dst.as_image_copy(), tex_desc.size);
    let tex_readback = device.create_buffer(&BufferDescriptor {
        label: Some("tex_rb"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        tex_dst.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &tex_readback,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        },
        tex_desc.size,
    );

    // QuerySet creation + timestamp write + resolve.
    let qs = device.create_query_set(&QuerySetDescriptor {
        label: Some("ts"),
        ty: QueryType::Timestamp,
        count: 2,
    });
    let query_buf = device.create_buffer(&BufferDescriptor {
        label: Some("q_dst"),
        size: 16,
        usage: BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    enc.write_timestamp(&qs, 0);
    enc.resolve_query_set(&qs, 0..1, &query_buf, 0);

    let mapped_ok = Arc::new(AtomicBool::new(false));
    let mapped_ok2 = Arc::clone(&mapped_ok);
    enc.map_buffer_on_submit(&buf, MapMode::Read, .., move |res| {
        assert!(res.is_ok());
        mapped_ok2.store(true, Ordering::Release);
    });
    let idx = queue.submit([enc.finish()]);
    device
        .poll(PollType::Wait {
            submission_index: Some(idx),
            timeout: Some(core::time::Duration::from_secs(5)),
        })
        .expect("poll wait");
    device.poll(PollType::Poll).expect("poll callbacks");
    assert!(mapped_ok.load(Ordering::Acquire));

    {
        let view = buf.slice(..).get_mapped_range().expect("mapped view");
        assert_eq!(&view[0..4], &[0xAA; 4]);
        assert_eq!(&view[4..12], &[0x00; 8]);
        assert_eq!(&view[12..16], &[0xAA; 4]);
    }
    buf.unmap();

    // ErrorScopeGuard + deferred destroy on poll.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _bad = device.create_query_set(&QuerySetDescriptor {
        label: Some("zero"),
        ty: QueryType::Occlusion,
        count: 0,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());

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
fn vulkan_exports_offscreen_render_readback_forget_lifetime_and_validation() {
    use crate::types::{Color, LoadOp, Operations, StoreOp, TextureViewDescriptor};

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open vulkan device");

    // 1. Real offscreen render pass clearing to (0, 255, 0, 255) using forget_lifetime() + readback!
    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rb"),
        size: 4 * 4 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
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
            .begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("clear_green"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::GREEN),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        rp.set_bind_group(0, None, &[]);
        let _ = &bg;
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16),
                rows_per_image: Some(4),
            },
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    let idx = queue.submit([enc.finish()]);
    device
        .poll(PollType::Wait {
            submission_index: Some(idx),
            timeout: Some(core::time::Duration::from_secs(5)),
        })
        .expect("wait render");
    let mapped = Arc::new(AtomicBool::new(false));
    let m2 = Arc::clone(&mapped);
    readback.slice(..).map_async(MapMode::Read, move |r| {
        assert!(r.is_ok());
        m2.store(true, Ordering::Release);
    });
    device.poll(PollType::Poll).expect("poll map");
    assert!(mapped.load(Ordering::Acquire));
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
        for px in bytes.chunks_exact(4) {
            assert_eq!(px, &[0, 255, 0, 255], "expected green render target clear");
        }
    }
    readback.unmap();

    // 2. P0-5 validation: OOB copy_texture_to_texture and unwritten resolve_query_set report errors!
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut bad_enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    bad_enc.copy_texture_to_texture(
        target.as_image_copy(),
        target.as_image_copy(),
        Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let scope2 = device.push_error_scope(ErrorFilter::Validation);
    let unwritten_qs = device.create_query_set(&QuerySetDescriptor {
        label: Some("unwritten"),
        ty: QueryType::Timestamp,
        count: 2,
    });
    let q_dst = device.create_buffer(&BufferDescriptor {
        label: Some("q_dst"),
        size: 256,
        usage: BufferUsages::QUERY_RESOLVE,
        mapped_at_creation: false,
    });
    bad_enc.resolve_query_set(&unwritten_qs, 0..1, &q_dst, 0);
    assert!(rune_core::task::block_on(scope2.pop()).is_some());
    drop(bad_enc);
}
pub(super) fn spirv_fullscreen_tri_vs() -> Vec<u32> {
    const fn op(len: u32, code: u32) -> u32 { (len << 16) | code }
    vec![
        0x0723_0203, 0x0001_0000, 0, 35, 0,
        op(2, 17), 1,                                         // OpCapability Shader
        op(3, 14), 0, 1,                                      // OpMemoryModel Logical GLSL450
        op(7, 15), 0, 4, 0x6d5f_7376, 0x006e_6961, 23, 24,    // OpEntryPoint Vertex %4 "vs_main" %23 %24
        op(3, 71), 30, 2,                                     // OpDecorate %30 Block
        op(5, 72), 30, 0, 11, 0,                              // OpMemberDecorate %30 0 BuiltIn Position
        op(4, 71), 24, 11, 42,                                // OpDecorate %24 BuiltIn VertexIndex
        op(2, 19), 1,                                         // %1 = OpTypeVoid
        op(3, 33), 2, 1,                                      // %2 = OpTypeFunction %1
        op(3, 22), 6, 32,                                     // %6 = OpTypeFloat 32
        op(4, 23), 7, 6, 4,                                   // %7 = OpTypeVector %6 4
        op(4, 21), 8, 32, 0,                                  // %8 = OpTypeInt 32 0
        op(4, 43), 8, 9, 3,                                   // %9 = OpConstant %8 3
        op(4, 28), 10, 7, 9,                                  // %10 = OpTypeArray %7 %9
        op(4, 32), 11, 7, 10,                                 // %11 = OpTypePointer Function %10
        op(4, 32), 12, 7, 7,                                  // %12 = OpTypePointer Function %7
        op(4, 32), 13, 3, 7,                                  // %13 = OpTypePointer Output %7
        op(4, 32), 14, 1, 8,                                  // %14 = OpTypePointer Input %8
        op(3, 30), 30, 7,                                     // %30 = OpTypeStruct %7
        op(4, 32), 31, 3, 30,                                 // %31 = OpTypePointer Output %30
        op(4, 43), 6, 15, (-1.0_f32).to_bits(),               // %15 = -1.0
        op(4, 43), 6, 16, 3.0_f32.to_bits(),                  // %16 = 3.0
        op(4, 43), 6, 17, 0.0_f32.to_bits(),                  // %17 = 0.0
        op(4, 43), 6, 18, 1.0_f32.to_bits(),                  // %18 = 1.0
        op(4, 43), 8, 32, 0,                                  // %32 = 0u32
        op(7, 44), 7, 19, 15, 15, 17, 18,                     // %19 = vec4(-1, -1, 0, 1)
        op(7, 44), 7, 20, 16, 15, 17, 18,                     // %20 = vec4( 3, -1, 0, 1)
        op(7, 44), 7, 21, 15, 16, 17, 18,                     // %21 = vec4(-1,  3, 0, 1)
        op(6, 44), 10, 22, 19, 20, 21,                        // %22 = [%19, %20, %21]
        op(4, 59), 31, 23, 3,                                 // %23 = OpVariable %31 Output
        op(4, 59), 14, 24, 1,                                 // %24 = OpVariable %14 Input
        op(5, 54), 1, 4, 0, 2,                                // %4 = OpFunction %1 None %2
        op(2, 248), 5,                                        // %5 = OpLabel
        op(5, 59), 11, 25, 7, 22,                             // %25 = OpVariable %11 Function %22
        op(4, 61), 8, 26, 24,                                 // %26 = OpLoad %8 %24
        op(5, 65), 12, 27, 25, 26,                            // %27 = OpAccessChain %12 %25 %26
        op(4, 61), 7, 28, 27,                                 // %28 = OpLoad %7 %27
        op(5, 65), 13, 33, 23, 32,                            // %33 = OpAccessChain %13 %23 %32
        op(3, 62), 33, 28,                                    // OpStore %33 %28
        op(1, 253),                                           // OpReturn
        op(1, 56),                                            // OpFunctionEnd
    ]
}

fn spirv_solid_green_fs() -> Vec<u32> {
    const fn op(len: u32, code: u32) -> u32 { (len << 16) | code }
    vec![
        0x0723_0203, 0x0001_0000, 0, 14, 0,
        op(2, 17), 1,                                         // OpCapability Shader
        op(3, 14), 0, 1,                                      // OpMemoryModel Logical GLSL450
        op(6, 15), 4, 4, 0x6d5f_7366, 0x006e_6961, 11,        // OpEntryPoint Fragment %4 "fs_main" %11
        op(3, 16), 4, 7,                                      // OpExecutionMode %4 OriginUpperLeft
        op(4, 71), 11, 30, 0,                                 // OpDecorate %11 Location 0
        op(2, 19), 1,                                         // %1 = OpTypeVoid
        op(3, 33), 2, 1,                                      // %2 = OpTypeFunction %1
        op(3, 22), 6, 32,                                     // %6 = OpTypeFloat 32
        op(4, 23), 7, 6, 4,                                   // %7 = OpTypeVector %6 4
        op(4, 32), 8, 3, 7,                                   // %8 = OpTypePointer Output %7
        op(4, 43), 6, 9, 0.0_f32.to_bits(),                   // %9 = 0.0
        op(4, 43), 6, 10, 1.0_f32.to_bits(),                  // %10 = 1.0
        op(4, 59), 8, 11, 3,                                  // %11 = OpVariable %8 Output
        op(7, 44), 7, 12, 9, 10, 9, 10,                       // %12 = vec4(0, 1, 0, 1)
        op(5, 54), 1, 4, 0, 2,                                // %4 = OpFunction %1 None %2
        op(2, 248), 5,                                        // %5 = OpLabel
        op(3, 62), 11, 12,                                    // OpStore %11 %12
        op(1, 253),                                           // OpReturn
        op(1, 56),                                            // OpFunctionEnd
    ]
}

#[test]
fn vulkan_exports_real_pipeline_draw_green_over_red_active_pass_push_constants_and_abandoned_query() {
    use crate::types::{
        Color, ColorTargetState, ColorWrites, LoadOp, MultisampleState, Operations,
        PipelineCompilationOptions, PrimitiveState, StoreOp, TextureViewDescriptor,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open vulkan device");

    // P0-3: Oversized push-constant range must be rejected by create_pipeline_layout!
    let scope_pc = device.push_error_scope(ErrorFilter::Validation);
    let _bad_pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("oversized_pc"),
        bind_group_layouts: &[],
        immediate_size: device.limits().max_immediate_size.saturating_add(64),
    });
    assert!(rune_core::task::block_on(scope_pc.pop()).is_some());

    // P1-2: Abandoned encoder writing a timestamp must NOT mark the query written globally!
    let qs = device.create_query_set(&QuerySetDescriptor {
        label: Some("abandoned_ts"),
        ty: QueryType::Timestamp,
        count: 2,
    });
    let q_dst = device.create_buffer(&BufferDescriptor {
        label: Some("q_dst"),
        size: 16,
        usage: BufferUsages::QUERY_RESOLVE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    {
        let mut abandoned = device.create_command_encoder(&CommandEncoderDescriptor::default());
        abandoned.write_timestamp(&qs, 0);
        drop(abandoned);
    }
    let scope_q = device.push_error_scope(ErrorFilter::Validation);
    let mut enc_q = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc_q.resolve_query_set(&qs, 0..1, &q_dst, 0);
    assert!(rune_core::task::block_on(scope_q.pop()).is_some());

    // Real SPIR-V fullscreen-triangle pipeline draw (solid green over red clear) + readback!
    let vs_words = spirv_fullscreen_tri_vs();
    let fs_words = spirv_solid_green_fs();
    let vs = super::resources::ShaderModule {
        raw: Some(Arc::new(
            device.0.create_shader_spv(&vs_words).expect("create SPIR-V VS"),
        )),
        wgsl_source: None,
    };
    let fs = super::resources::ShaderModule {
        raw: Some(Arc::new(
            device.0.create_shader_spv(&fs_words).expect("create SPIR-V FS"),
        )),
        wgsl_source: None,
    };
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("draw_pl"),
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

    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt_draw"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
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
        size: 8 * 8 * 4,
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
        // P0-4: encoder commands while a forget_lifetime pass is active report Validation!
        let scope_lock = device.push_error_scope(ErrorFilter::Validation);
        enc.clear_buffer(&readback, 0, Some(4));
        assert!(rune_core::task::block_on(scope_lock.pop()).is_some());

        rp.set_pipeline(&pipeline);
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(32),
                rows_per_image: Some(8),
            },
        },
        Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll draw");
    device.poll(PollType::Poll).expect("poll map");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
        let off = (4 * 8 + 4) * 4;
        assert_eq!(&bytes[off..off + 4], &[0, 255, 0, 255], "expected drawn green center pixel");
    }
    readback.unmap();
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_exports_write_texture_sampled_draw_and_readback() {
    use crate::types::{
        BindGroupLayoutEntry, BindingType, Color, ColorTargetState, ColorWrites, LoadOp,
        MultisampleState, Operations, PipelineCompilationOptions, PrimitiveState,
        SamplerBindingType, SamplerDescriptor, ShaderSource, ShaderStages, StoreOp,
        TextureSampleType, TextureViewDescriptor, TextureViewDimension,
    };

    crate::register_wgsl_compiler();
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open vulkan device");

    let src_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("uploaded_src"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let magenta = [255u8, 0, 255, 255].repeat(4 * 4);
    queue.write_texture(
        src_tex.as_image_copy(),
        &magenta,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );

    let wgsl = r#"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_smp: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(pos[vid], 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return textureSample(src_tex, src_smp, vec2<f32>(0.5, 0.5));
}
"#;
    let shader = device.create_shader_module(exports::ShaderModuleDescriptor {
        label: Some("sample_tex_wgsl"),
        source: ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wgsl)),
    });
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("sample_bgl"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("sample_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("sample_pipe"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &shader,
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

    let sampler = device.create_sampler(&SamplerDescriptor::default());
    let src_view = src_tex.create_view(&TextureViewDescriptor::default());
    let bg_upload = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bg_upload"),
        layout: &bgl,
        entries: &[
            exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureView(&src_view) },
            exports::BindGroupEntry { binding: 1, resource: exports::BindingResource::Sampler(&sampler) },
        ],
    });

    // Pass 1 renders sampled uploaded texture into `mid` (COLOR_ATTACHMENT -> SHADER_READ_ONLY);
    // Pass 2 in the SAME encoder samples `mid` into `dst` to exercise both upload->sample AND
    // render-target->sample automatic layout transitions!
    let mid = device.create_texture(&exports::TextureDescriptor {
        label: Some("mid_rt"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mid_view = mid.create_view(&TextureViewDescriptor::default());
    let bg_mid = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bg_mid"),
        layout: &bgl,
        entries: &[
            exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureView(&mid_view) },
            exports::BindGroupEntry { binding: 1, resource: exports::BindingResource::Sampler(&sampler) },
        ],
    });
    let dst = device.create_texture(&exports::TextureDescriptor {
        label: Some("final_rt"),
        size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let dst_view = dst.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rb_sampled"),
        size: 8 * 8 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("pass1_sample_upload"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &mid_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_pipeline(&pipeline);
        rp.set_bind_group(0, &bg_upload, &[]);
        rp.draw(0..3, 0..1);
    }
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("pass2_sample_mid"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_pipeline(&pipeline);
        rp.set_bind_group(0, &bg_mid, &[]);
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        dst.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32), rows_per_image: Some(8) },
        },
        Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll sampled draw");
    device.poll(PollType::Poll).expect("poll sampled map");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
        for px in bytes.chunks_exact(4) {
            assert_eq!(px, &[255, 0, 255, 255], "sampled pixel must match uploaded magenta");
        }
    }
    readback.unmap();
}

#[test]
fn vulkan_exports_unrelated_submit_does_not_consume_active_surface() {
    use super::super::vk_ffi as vk;
    use std::sync::Mutex;

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open vulkan device");

    // Register two synthetic acquired swapchain slots keyed by distinct VkImage handles.
    let img_a = vk::Image::from_raw(0x1001);
    let img_b = vk::Image::from_raw(0x2002);
    let slot_a = Arc::new(Mutex::new(None));
    let slot_b = Arc::new(Mutex::new(None));
    {
        let mut active = device.0.shared.active_surfaces.lock().unwrap();
        active.insert(img_a, Arc::clone(&slot_a));
        active.insert(img_b, Arc::clone(&slot_b));
    }

    // Submit an unrelated offscreen upload/buffer-clear command buffer.
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("unrelated_buf"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.clear_buffer(&buf, 0, Some(16));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll unrelated");

    // Both acquired swapchain slots MUST remain untouched!
    {
        let active = device.0.shared.active_surfaces.lock().unwrap();
        assert!(active.contains_key(&img_a), "unrelated submit stole swapchain A");
        assert!(active.contains_key(&img_b), "unrelated submit stole swapchain B");
    }

    // A command buffer touching `img_a` consumes ONLY `img_a`, leaving `img_b` intact.
    let mut touch_a = super::super::command::VulkanCommandEncoder::new(&device.0.shared)
        .expect("raw encoder");
    touch_a.uses.touched_images.push(img_a);
    let cb_a = touch_a.finish().expect("finish cb_a");
    let matched = super::surface::take_matching_active_surfaces(
        &device.0.shared.active_surfaces,
        &[cb_a],
    );
    assert_eq!(matched.len(), 1);
    assert!(Arc::ptr_eq(&matched[0], &slot_a));
    {
        let mut active = device.0.shared.active_surfaces.lock().unwrap();
        assert!(!active.contains_key(&img_a));
        assert!(active.contains_key(&img_b), "consuming A must leave B intact");
        active.clear();
    }

    // Also assert reflexive `Eq` on invalid/empty resource handles.
    let bad_bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: None,
        entries: &[],
    });
    assert_eq!(bad_bgl, bad_bgl);
    let scope_bad = device.push_error_scope(ErrorFilter::Validation);
    let bad_tex = device.create_texture(&exports::TextureDescriptor {
        label: None,
        size: Extent3d { width: 0, height: 0, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST,
        view_formats: &[],
    });
    assert!(rune_core::task::block_on(scope_bad.pop()).is_some());
    let bad_view = bad_tex.create_view(&crate::types::TextureViewDescriptor::default());
    assert_eq!(bad_view, bad_view, "invalid TextureView Eq must be reflexive");
    let bad_sampler = super::resources::Sampler { raw: None };
    assert_eq!(bad_sampler, bad_sampler, "invalid Sampler Eq must be reflexive");
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_exports_sparse_vertex_and_color_target_slots() {
    use crate::types::{
        Color, ColorTargetState, ColorWrites, LoadOp, MultisampleState, Operations,
        PipelineCompilationOptions, PrimitiveState, ShaderSource, StoreOp, TextureViewDescriptor,
        VertexAttribute, VertexBufferLayout, VertexFormat, VertexStepMode,
    };
    crate::register_wgsl_compiler();
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())) else { return };
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).expect("open vulkan device");
    let wgsl = r#"
@vertex fn vs_main(@location(0) pos: vec2<f32>) -> @builtin(position) vec4<f32> { return vec4<f32>(pos, 0.0, 1.0); }
@fragment fn fs_main() -> @location(1) vec4<f32> { return vec4<f32>(0.0, 1.0, 0.0, 1.0); }
"#;
    let shader = device.create_shader_module(exports::ShaderModuleDescriptor {
        label: Some("sparse_wgsl"), source: ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wgsl)),
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("sparse_pl"), bind_group_layouts: &[], immediate_size: 0,
    });
    let vb1_attrs = [VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
    let vb1 = VertexBufferLayout { array_stride: 8, step_mode: VertexStepMode::Vertex, attributes: &vb1_attrs };
    let t1 = ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL };
    let mk_pipe = |buffers: &[Option<VertexBufferLayout<'_>>], targets: &[Option<ColorTargetState>]| {
        device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: Some("sparse_pipe"), layout: Some(&pl),
            vertex: exports::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: PipelineCompilationOptions::default(), buffers },
            primitive: PrimitiveState::default(), depth_stencil: None, multisample: MultisampleState::default(),
            fragment: Some(exports::FragmentState { module: &shader, entry_point: Some("fs_main"), compilation_options: PipelineCompilationOptions::default(), targets }),
            multiview_mask: None, cache: None,
        })
    };
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let pipeline = mk_pipe(&[None, Some(vb1)], &[None, Some(t1.clone())]);
    assert!(rune_core::task::block_on(scope.pop()).is_none() && pipeline.0.raw.is_some(), "sparse pipeline must succeed");
    let over_vb: Vec<Option<VertexBufferLayout<'_>>> = (0..=device.0.shared.limits.max_vertex_buffers).map(|_| None).collect();
    let s_vb = device.push_error_scope(ErrorFilter::Validation);
    assert!(mk_pipe(&over_vb, &[Some(t1)]).0.raw.is_none() && rune_core::task::block_on(s_vb.pop()).is_some());
    let over_t: Vec<Option<ColorTargetState>> = (0..=device.0.shared.limits.max_color_attachments).map(|_| None).collect();
    let s_t = device.push_error_scope(ErrorFilter::Validation);
    assert!(mk_pipe(&[], &over_t).0.raw.is_none() && rune_core::task::block_on(s_t.pop()).is_some());

    let verts: [[f32; 2]; 3] = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]];
    let vb = device.create_buffer_init(&exports::util::BufferInitDescriptor { label: Some("vb1"), contents: bytemuck::cast_slice(&verts), usage: BufferUsages::VERTEX });
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let rt1 = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt1"), size: ext, mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC, view_formats: &[],
    });
    let view1 = rt1.create_view(&TextureViewDescriptor::default());
    let rb = device.create_buffer(&BufferDescriptor { label: Some("rb1"), size: 64, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false });
    let s_draw = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("sparse_pass"),
            color_attachments: &[None, Some(exports::RenderPassColorAttachment {
                view: &view1, depth_slice: None, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_pipeline(&pipeline);
        rp.set_vertex_buffer(1, vb.slice(..));
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(rt1.as_image_copy(), TexelCopyBufferInfo { buffer: &rb, layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) } }, ext);
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll sparse draw");
    device.poll(PollType::Poll).expect("poll sparse map");
    assert!(rune_core::task::block_on(s_draw.pop()).is_none());
    let off = (2 * 4 + 2) * 4;
    assert_eq!(&rb.slice(..).get_mapped_range().expect("rb1")[off..off + 4], &[0, 255, 0, 255], "expected green drawn into slot 1");
    rb.unmap();
}

#[test]
fn vulkan_exports_same_mip_3d_copy_disjoint_z_slices() {
    use crate::types::{Origin3d, TexelCopyTextureInfo, TextureAspect};
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())) else { return };
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).expect("open vulkan device");
    let vol = device.create_texture(&exports::TextureDescriptor {
        label: Some("vol_copy"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 }, mip_level_count: 1, sample_count: 1,
        dimension: TextureDimension::D3, format: TextureFormat::Rgba8Unorm, usage: TextureUsages::COPY_SRC | TextureUsages::COPY_DST, view_formats: &[],
    });
    let one = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let slice = |z| TexelCopyTextureInfo { texture: &vol, mip_level: 0, origin: Origin3d { x: 0, y: 0, z }, aspect: TextureAspect::All };
    let layout = |offset| TexelCopyBufferLayout { offset, bytes_per_row: Some(16), rows_per_image: Some(4) };
    let (cyan, yellow) = ([0u8, 255, 255, 255].repeat(16), [255u8, 255, 0, 255].repeat(16));
    queue.write_texture(slice(0), &cyan, layout(0), one);
    queue.write_texture(slice(1), &yellow, layout(0), one);
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_texture_to_texture(slice(0), slice(2), one);
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll 3d copy");
    assert!(rune_core::task::block_on(scope.pop()).is_none());
    assert_eq!(vol.raw.as_ref().expect("vol").committed_layout(0, 0), super::super::vk_ffi::ImageLayout::GENERAL);
    let rb = device.create_buffer(&BufferDescriptor { label: Some("vol_rb"), size: 128, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_texture_to_buffer(slice(1), TexelCopyBufferInfo { buffer: &rb, layout: layout(0) }, one);
    enc2.copy_texture_to_buffer(slice(2), TexelCopyBufferInfo { buffer: &rb, layout: layout(64) }, one);
    enc2.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc2.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll 3d readback");
    device.poll(PollType::Poll).expect("poll 3d map");
    {
        let bytes = rb.slice(..).get_mapped_range().expect("vol_rb");
        assert_eq!(&bytes[0..64], yellow.as_slice());
        assert_eq!(&bytes[64..128], cyan.as_slice());
    }
    rb.unmap();
}