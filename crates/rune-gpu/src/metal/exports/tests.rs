use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_objc::metal::MTLPixelFormat;

use crate::types::{
    BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, DeviceDescriptor,
    DeviceLostReason, ErrorFilter, Extent3d, InstanceDescriptor, LoadOp, MapMode, Operations,
    PollType, RequestAdapterOptions, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::{self as exports, util::DeviceExt as _};

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    assert_eq!(adapter.get_info().backend, crate::types::Backend::Metal);
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

#[test]
fn metal_exports_facade_identity_iosurface_validation_and_buffer_copy() {
    let Some((device, queue)) = open_metal() else { return };
    let Some((device2, _queue2)) = open_metal() else { return };
    assert_ne!(device.key(), device2.key());
    let _raw = device.raw_metal_device();
    assert!(device.current_allocated_size().is_some());

    // P2-4: IOSurface validation rejects null, bad plane, mip_level_count > 1, 3D, and format mismatch!
    let base_desc = exports::TextureDescriptor {
        label: Some("iosurf"),
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Bgra8Unorm,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    // SAFETY: null pointer rejected before touching Objective-C.
    let err = unsafe {
        device.texture_from_iosurface(
            core::ptr::null_mut(),
            0,
            MTLPixelFormat::BGRA8Unorm,
            &base_desc,
            Arc::new(()),
        )
    }
    .unwrap_err();
    assert!(err.contains("null IOSurfaceRef"), "unexpected error: {err}");

    let non_null_sentinel = core::ptr::dangling_mut::<core::ffi::c_void>();
    let bad_mip = exports::TextureDescriptor { mip_level_count: 2, ..base_desc };
    // SAFETY: invalid mip_level_count is rejected before dereferencing the sentinel IOSurfaceRef.
    let err = unsafe {
        device.texture_from_iosurface(non_null_sentinel, 0, MTLPixelFormat::BGRA8Unorm, &bad_mip, Arc::new(()))
    };
    assert!(err.unwrap_err().contains("mip_level_count"));

    let bad_dim = exports::TextureDescriptor { dimension: TextureDimension::D3, ..base_desc };
    // SAFETY: invalid dimension is rejected before dereferencing the sentinel IOSurfaceRef.
    let err = unsafe {
        device.texture_from_iosurface(non_null_sentinel, 0, MTLPixelFormat::BGRA8Unorm, &bad_dim, Arc::new(()))
    };
    assert!(err.unwrap_err().contains("TextureDimension::D2"));

    // SAFETY: invalid plane index is rejected before dereferencing the sentinel IOSurfaceRef.
    let err = unsafe {
        device.texture_from_iosurface(non_null_sentinel, 3, MTLPixelFormat::BGRA8Unorm, &base_desc, Arc::new(()))
    };
    assert!(err.unwrap_err().contains("plane index"));

    // SAFETY: mismatched pixel format is rejected before dereferencing the sentinel IOSurfaceRef.
    let err = unsafe {
        device.texture_from_iosurface(non_null_sentinel, 0, MTLPixelFormat::RGBA8Unorm, &base_desc, Arc::new(()))
    };
    assert!(err.unwrap_err().contains("does not match"));

    // Zero-vtable buffer write (including staging fallback while an encoder is open!) + copy + clear + readback.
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
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    // Staging write_buffer while `enc` is recording!
    queue.write_buffer(&src, 4, &[9, 10, 11, 12]);
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, Some(8));
    enc.clear_buffer(&dst, 8, Some(8));
    let mapped_ok = Arc::new(AtomicBool::new(false));
    let m2 = Arc::clone(&mapped_ok);
    enc.map_buffer_on_submit(&dst, MapMode::Read, .., move |r| {
        assert!(r.is_ok());
        m2.store(true, Ordering::Release);
    });
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll metal");
    assert!(mapped_ok.load(Ordering::Acquire));
    {
        let view = dst.slice(..).get_mapped_range().expect("mapped view");
        assert_eq!(&*view, &[1, 2, 3, 4, 9, 10, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
    dst.unmap();

    // Deferred destroy on poll.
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
fn metal_exports_offscreen_render_readback_forget_lifetime_and_unified_error_hub() {
    let Some((device, queue)) = open_metal() else { return };

    // Real offscreen render pass clearing to Color::RED using forget_lifetime() + copy_texture_to_buffer!
    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt_red"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rb_red"),
        size: 256 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp: exports::RenderPass<'static> = enc
            .begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("clear_red"),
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
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("wait metal render");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped red pixels");
        for row in 0..4 {
            let start = row * 256;
            for px in bytes[start..start + 16].chunks_exact(4) {
                assert_eq!(px, &[255, 0, 0, 255], "expected red render target clear");
            }
        }
    }
    readback.unmap();

    // P1-5: Unified ErrorHub captures native Metal validation errors from Shared::report!
    let scope = device.push_error_scope(ErrorFilter::Validation);
    queue.write_buffer(&readback, 9999, &[1, 2, 3, 4]);
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_some(), "unified ErrorHub must capture native Metal validation errors");
}

#[test]
#[should_panic(expected = "overlapping mutable mapped range")]
fn metal_exports_overlapping_mutable_mapped_range_panics() {
    let Some((device, _queue)) = open_metal() else {
        panic!("overlapping mutable mapped range");
    };
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("overlap"),
        size: 32,
        usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    let _v1 = buf.slice(0..16).get_mapped_range_mut().unwrap();
    let _v2 = buf.slice(8..24).get_mapped_range_mut().unwrap();
}

#[test]
#[should_panic(expected = "views are still alive")]
fn metal_exports_unmap_while_view_alive_panics() {
    let Some((device, _queue)) = open_metal() else {
        panic!("views are still alive");
    };
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("alive_view"),
        size: 16,
        usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    let _v1 = buf.slice(..).get_mapped_range_mut().unwrap();
    buf.unmap();
}
#[test]
fn metal_exports_real_pipeline_draw_green_over_red_mapped_exclusion_and_vertex_depth_validation() {
    use crate::types::{
        Color, ColorTargetState, ColorWrites, CompareFunction, DepthBiasState, DepthStencilState,
        LoadOp, MultisampleState, Operations, PipelineCompilationOptions, PrimitiveState,
        StencilState, StoreOp, TexelCopyBufferInfo,
        TexelCopyBufferLayout, TextureViewDescriptor, VertexAttribute, VertexBufferLayout,
        VertexFormat, VertexStepMode,
    };

    let Some((device, queue)) = open_metal() else {
        return;
    };

    // P0-2: Mapped buffer must reject Queue::write_buffer & encoder clear_buffer via ErrorHub!
    let mapped_buf = device.create_buffer(&BufferDescriptor {
        label: Some("mapped_guard"),
        size: 32,
        usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_DST,
        mapped_at_creation: true,
    });
    let scope_w = device.push_error_scope(ErrorFilter::Validation);
    queue.write_buffer(&mapped_buf, 0, &[1, 2, 3, 4]);
    assert!(rune_core::task::block_on(scope_w.pop()).is_some());
    mapped_buf.unmap();

    // P0-2: unmap() cancels a pending map_async cleanly without leaving buffer mapped!
    let rb_cancel = device.create_buffer(&BufferDescriptor {
        label: Some("cancel_map"),
        size: 16,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let cancel_err = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ce2 = std::sync::Arc::clone(&cancel_err);
    rb_cancel.map_async(MapMode::Read, .., move |r| {
        if r.is_err() {
            ce2.store(true, std::sync::atomic::Ordering::Release);
        }
    });
    rb_cancel.unmap();
    device.poll(PollType::wait_indefinitely()).ok();
    assert!(rb_cancel.slice(..).get_mapped_range().is_err());

    // Pure native MSL fullscreen-triangle RenderPipeline (draws solid green over red clear, zero naga)!
    let msl = r#"
#include <metal_stdlib>
using namespace metal;
vertex float4 vs_main(uint vid [[vertex_id]]) {
    const float2 pos[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    return float4(pos[vid], 0.0, 1.0);
}
fragment float4 fs_main() {
    return float4(0.0, 1.0, 0.0, 1.0);
}
"#;
    let msl_src = rune_objc::NSString::from_str(msl);
    let lib = device
        .raw_metal_device()
        .new_library_with_source(&msl_src, None)
    .expect("compile native MSL fullscreen triangle library");
    let shader = super::resources::ShaderModule {
        raw: std::sync::Arc::new(super::super::shader::ShaderModule::Library {
            library: Ok(lib),
            entries: vec![
                ("vs_main".to_owned(), [1, 1, 1]),
                ("fs_main".to_owned(), [1, 1, 1]),
            ],
        }),
    };
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("empty_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });

    // P1-5: Unsupported VertexFormat::Float64 must report Validation (never fall back to Float32x4)!
    let scope_vf = device.push_error_scope(ErrorFilter::Validation);
    let _bad_vf = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("bad_vf"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[Some(VertexBufferLayout {
                array_stride: 8,
                step_mode: VertexStepMode::Vertex,
                attributes: &[VertexAttribute {
                    format: VertexFormat::Float64,
                    offset: 0,
                    shader_location: 0,
                }],
            })],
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
    assert!(rune_core::task::block_on(scope_vf.pop()).is_some());

    // Non-color-renderable WebGPU target formats must report Validation before Metal PSO creation.
    for (slot_idx, bad_fmt) in [
        (0usize, TextureFormat::Rgba8Snorm), (0, TextureFormat::R8Snorm),
        (0, TextureFormat::Rg8Snorm), (0, TextureFormat::Rgb9e5Ufloat),
        (0, TextureFormat::Rg11b10Ufloat), (0, TextureFormat::Depth32Float),
        (0, TextureFormat::Bc7RgbaUnorm), (0, TextureFormat::NV12),
        (1, TextureFormat::Rgba8Snorm),
    ] {
        let ct = ColorTargetState { format: bad_fmt, blend: None, write_mask: ColorWrites::ALL };
        let one = [Some(ct.clone())];
        let two = [None, Some(ct)];
        let scope_ct = device.push_error_scope(ErrorFilter::Validation);
        let bad_ct = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: Some("bad_ct"), layout: Some(&pl),
            vertex: exports::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: PipelineCompilationOptions::default(), buffers: &[] },
            primitive: PrimitiveState::default(), depth_stencil: None, multisample: MultisampleState::default(),
            fragment: Some(exports::FragmentState { module: &shader, entry_point: Some("fs_main"), compilation_options: PipelineCompilationOptions::default(), targets: if slot_idx == 1 { two.as_slice() } else { one.as_slice() } }),
            multiview_mask: None, cache: None,
        });
        assert!(bad_ct.raw().is_none(), "{bad_fmt:?} must return an invalid render pipeline");
        let msg = rune_core::task::block_on(scope_ct.pop())
            .unwrap_or_else(|| panic!("{bad_fmt:?} must report a validation error"))
            .to_string();
        assert!(msg.contains("bad_ct") && msg.contains("not color-renderable"), "{bad_fmt:?}: {msg}");
    }

    // P1-5: Depth-stencil pipeline creation succeeds with real MTLDepthStencilDescriptor!
    let _ds_pipe = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("ds_tri"),
        layout: Some(&pl),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: Some(DepthStencilState {
            format: TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(CompareFunction::LessEqual),
            stencil: StencilState::default(),
            bias: DepthBiasState::default(),
        }),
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

    let pipeline = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("green_tri"),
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
        size: 256 * 8,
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
        // P0-4: encoder commands while a forget_lifetime pass is still open report Validation!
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
                bytes_per_row: Some(256),
                rows_per_image: Some(8),
            },
        },
        Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll draw");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
        let off = 4 * 256 + 4 * 4;
        assert_eq!(&bytes[off..off + 4], &[0, 255, 0, 255], "expected drawn green center pixel");
    }
    readback.unmap();
}

#[test]
fn metal_adapter_infos_matches_enumerate_adapters_and_device_adapter_info() {
    use crate::types::{Backend, Backends};

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapters = rune_core::task::block_on(instance.enumerate_adapters(Backends::METAL));
    let enumerated: Vec<crate::types::AdapterInfo> = adapters.iter().map(exports::Adapter::get_info).collect();

    assert_eq!(super::super::adapter_infos(), enumerated);
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        let top = crate::Instance::new(InstanceDescriptor::new_without_display_handle());
        assert_eq!(crate::pick::enumerate_adapter_infos(&top), enumerated);
    }

    for info in &enumerated {
        assert_eq!(info.backend, Backend::Metal);
    }
    if let Some(adapter) = adapters.first()
        && let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    {
        assert_eq!(device.adapter_info(), adapter.get_info());
    }
}

#[test]
fn empty_buffer_usage_reports_labeled_validation_error() {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())) else {
        return;
    };
    let r64 = adapter.get_texture_format_features(TextureFormat::R64Uint);
    assert!(r64.allowed_usages.is_empty() && r64.flags.is_empty());

    if let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())) {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let _invalid = device.create_buffer(&BufferDescriptor {
            label: Some("empty-usage-probe"),
            size: 4,
            usage: BufferUsages::empty(),
            mapped_at_creation: false,
        });
        let err = rune_core::task::block_on(scope.pop()).expect("empty buffer usage must report validation error");
        assert!(format!("{err}").contains("empty-usage-probe"), "unexpected error: {err}");
    }
}

#[test]
fn metal_exports_texture_view_srgb_subresource_and_stencil_readback() {
    use crate::types::{
        BindGroupLayoutEntry, BindingType, ColorTargetState, ColorWrites, FilterMode,
        MultisampleState, Origin3d, PipelineCompilationOptions, PrimitiveState,
        SamplerBindingType, SamplerDescriptor, ShaderStages, TexelCopyTextureInfo, TextureAspect,
        TextureSampleType, TextureViewDimension,
    };
    use rune_objc::metal::MTLTextureType;

    let Some((device, queue)) = open_metal() else { return };
    let msl = r#"
#include <metal_stdlib>
using namespace metal;
vertex float4 vs_main(uint vid [[vertex_id]]) {
    const float2 pos[3] = { float2(-1.0, -1.0), float2(3.0, -1.0), float2(-1.0, 3.0) };
    return float4(pos[vid], 0.0, 1.0);
}
fragment float4 fs_2d(texture2d<float> tex [[texture(0)]], sampler smp [[sampler(0)]]) {
    return tex.sample(smp, float2(0.5, 0.5), level(0.0));
}
fragment float4 fs_2d_array(texture2d_array<float> tex [[texture(0)]], sampler smp [[sampler(0)]]) {
    return tex.sample(smp, float2(0.5, 0.5), 0u, level(0.0));
}
fragment float4 fs_stencil(texture2d<uint> tex [[texture(0)]]) {
    return float4(float(tex.read(uint2(0, 0), 0u).x) / 255.0, 0.0, 0.0, 1.0);
}
"#;
    let msl_src = rune_objc::NSString::from_str(msl);
    let lib = device.raw_metal_device().new_library_with_source(&msl_src, None)
        .expect("compile texture-view MSL library");
    let shader = super::resources::ShaderModule {
        raw: Arc::new(super::super::shader::ShaderModule::Library {
            library: Ok(lib),
            entries: vec![
                ("vs_main".to_owned(), [1, 1, 1]),
                ("fs_2d".to_owned(), [1, 1, 1]),
                ("fs_2d_array".to_owned(), [1, 1, 1]),
                ("fs_stencil".to_owned(), [1, 1, 1]),
            ],
        }),
    };
    let make_pipe = |fs: &str, sample_type, view_dimension, with_sampler| {
        let mut entries = vec![BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture { sample_type, view_dimension, multisampled: false },
            count: None,
        }];
        if with_sampler {
            entries.push(BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            });
        }
        let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor { label: Some(fs), entries: &entries });
        let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor { label: Some(fs), bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
        let pipe = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: Some(fs),
            layout: Some(&pl),
            vertex: exports::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: PipelineCompilationOptions::default(), buffers: &[] },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(exports::FragmentState {
                module: &shader,
                entry_point: Some(fs),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &[Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        (bgl, pipe)
    };
    let (bgl_2d, pipe_2d) = make_pipe("fs_2d", TextureSampleType::Float { filterable: true }, TextureViewDimension::D2, true);
    let (bgl_arr, pipe_arr) = make_pipe("fs_2d_array", TextureSampleType::Float { filterable: true }, TextureViewDimension::D2Array, true);
    let (bgl_st, pipe_st) = make_pipe("fs_stencil", TextureSampleType::Uint, TextureViewDimension::D2, false);
    let sampler = device.create_sampler(&SamplerDescriptor { mag_filter: FilterMode::Nearest, min_filter: FilterMode::Nearest, ..Default::default() });
    let sample_rgba = |bgl: &exports::BindGroupLayout, pipe: &exports::RenderPipeline, smp: Option<&exports::Sampler>, view: &exports::TextureView| -> [u8; 4] {
        let mut entries = vec![exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureView(view) }];
        if let Some(s) = smp {
            entries.push(exports::BindGroupEntry { binding: 1, resource: exports::BindingResource::Sampler(s) });
        }
        let bg = device.create_bind_group(&exports::BindGroupDescriptor { label: None, layout: bgl, entries: &entries });
        let target = device.create_texture(&exports::TextureDescriptor {
            label: Some("tv_rt"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm, usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC, view_formats: &[],
        });
        let tv = target.create_view(&TextureViewDescriptor::default());
        let rb = device.create_buffer(&BufferDescriptor { label: Some("tv_rb"), size: 256 * 4, usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &tv, depth_slice: None, resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.set_pipeline(pipe);
            rp.set_bind_group(0, &bg, &[]);
            rp.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            target.as_image_copy(),
            TexelCopyBufferInfo { buffer: &rb, layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) } },
            Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        );
        enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll sample_rgba");
        let px = {
            let bytes = rb.slice(..).get_mapped_range().expect("mapped sample");
            [bytes[0], bytes[1], bytes[2], bytes[3]]
        };
        rb.unmap();
        px
    };

    // sRGB vs aliased plain Rgba8Unorm sampling.
    let srgb = device.create_texture(&exports::TextureDescriptor {
        label: Some("srgb_src"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb, usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[TextureFormat::Rgba8Unorm],
    });
    let texel = [106u8, 180, 64, 255];
    queue.write_texture(srgb.as_image_copy(), &texel.repeat(16), TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) }, Extent3d { width: 4, height: 4, depth_or_array_layers: 1 });
    let srgb_view = srgb.create_view(&TextureViewDescriptor::default());
    let unorm_view = srgb.create_view(&TextureViewDescriptor { label: Some("unorm_alias"), format: Some(TextureFormat::Rgba8Unorm), ..Default::default() });
    assert_eq!(srgb_view.raw.raw.mtl_format, MTLPixelFormat::RGBA8Unorm_sRGB);
    assert!(core::ptr::addr_eq(
        rune_objc::Retained::as_ptr(srgb.raw.raw.raw.as_ref().expect("parent")),
        rune_objc::Retained::as_ptr(srgb_view.raw.raw.raw.as_ref().expect("whole view")),
    ), "whole-texture default view must reuse the backing MTLTexture");
    assert_eq!(unorm_view.raw.raw.mtl_format, MTLPixelFormat::RGBA8Unorm);
    assert_eq!(unorm_view.raw.raw.raw.as_ref().expect("alias view").pixel_format(), MTLPixelFormat::RGBA8Unorm);
    let got_srgb = sample_rgba(&bgl_2d, &pipe_2d, Some(&sampler), &srgb_view);
    for (got, exp) in got_srgb.into_iter().zip([37u8, 117, 13, 255]) {
        assert!(got.abs_diff(exp) <= 1, "expected linearized sRGB ~[37, 117, 13, 255], got {got_srgb:?}");
    }
    assert_eq!(sample_rgba(&bgl_2d, &pipe_2d, Some(&sampler), &unorm_view), texel);

    // 2-mip x 2-layer sub-mip and D2Array slice isolation.
    let mip_arr = device.create_texture(&exports::TextureDescriptor {
        label: Some("mip_arr"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 2 },
        mip_level_count: 2, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST, view_formats: &[],
    });
    let fills = [(0u32, 0u32, 4u32, [10u8, 20, 30, 255]), (1, 0, 2, [40, 50, 60, 255]), (0, 1, 4, [70, 80, 90, 255]), (1, 1, 2, [200, 150, 100, 255])];
    for (mip, layer, dim, color) in fills {
        queue.write_texture(
            TexelCopyTextureInfo { texture: &mip_arr, mip_level: mip, origin: Origin3d { x: 0, y: 0, z: layer }, aspect: TextureAspect::All },
            &color.repeat((dim * dim) as usize),
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(dim * 4), rows_per_image: Some(dim) },
            Extent3d { width: dim, height: dim, depth_or_array_layers: 1 },
        );
    }
    for (mip, layer, _, color) in fills {
        let v = mip_arr.create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::D2), base_mip_level: mip, mip_level_count: Some(1),
            base_array_layer: layer, array_layer_count: Some(1), ..Default::default()
        });
        assert_eq!(sample_rgba(&bgl_2d, &pipe_2d, Some(&sampler), &v), color, "mip={mip} layer={layer}");
    }
    let arr_slice = mip_arr.create_view(&TextureViewDescriptor {
        dimension: Some(TextureViewDimension::D2Array), base_mip_level: 1, mip_level_count: Some(1),
        base_array_layer: 1, array_layer_count: Some(1), ..Default::default()
    });
    assert_eq!(arr_slice.raw.raw.raw.as_ref().expect("arr slice").texture_type(), MTLTextureType::Type2DArray);
    assert_eq!(sample_rgba(&bgl_arr, &pipe_arr, Some(&sampler), &arr_slice), [200, 150, 100, 255]);

    // Depth32FloatStencil8 StencilOnly (`X32_Stencil8`) view and GPU readback.
    let ds = device.create_texture(&exports::TextureDescriptor {
        label: Some("ds32s8"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Depth32FloatStencil8, usage: TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    let st_view = ds.create_view(&TextureViewDescriptor { label: Some("stencil"), aspect: TextureAspect::StencilOnly, ..Default::default() });
    let d_view = ds.create_view(&TextureViewDescriptor { label: Some("depth"), aspect: TextureAspect::DepthOnly, ..Default::default() });
    assert_eq!(st_view.raw.raw.mtl_format, MTLPixelFormat::X32_Stencil8);
    assert_eq!(st_view.raw.raw.raw.as_ref().expect("stencil view").pixel_format(), MTLPixelFormat::X32_Stencil8);
    assert_eq!(d_view.raw.raw.mtl_format, MTLPixelFormat::Depth32Float_Stencil8);
    assert!(d_view.raw.raw.raw.is_some());
    let ds_all = ds.create_view(&TextureViewDescriptor::default());
    let dummy = device.create_texture(&exports::TextureDescriptor {
        label: Some("ds_color"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    let dummy_view = dummy.create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let _rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &dummy_view, depth_slice: None, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
            })],
            depth_stencil_attachment: Some(exports::RenderPassDepthStencilAttachment {
                view: &ds_all,
                depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
                stencil_ops: Some(Operations { load: LoadOp::Clear(0x5A), store: StoreOp::Store }),
            }),
            ..Default::default()
        });
    }
    queue.submit([enc.finish()]);
    assert_eq!(sample_rgba(&bgl_st, &pipe_st, None, &st_view), [0x5A, 0, 0, 255]);
}

#[test]
fn metal_exports_texture_view_validation_oom_and_invalid_parent() {
    use crate::types::{TextureAspect, TextureViewDimension};
    use rune_objc::metal::{MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};

    let Some((device, _queue)) = open_metal() else { return };
    let expect_validation = |tex: &exports::Texture, desc: &TextureViewDescriptor<crate::types::Label<'_>>, why: &str| {
        let scope = device.push_error_scope(ErrorFilter::Validation);
        let view = tex.create_view(desc);
        assert!(view.raw.raw.raw.is_none(), "{why}: expected invalid view");
        assert!(rune_core::task::block_on(scope.pop()).is_some(), "{why}: expected validation error");
    };

    let no_alias = device.create_texture(&exports::TextureDescriptor {
        label: Some("no_alias"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 2 },
        mip_level_count: 2, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb, usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST, view_formats: &[],
    });
    expect_validation(&no_alias, &TextureViewDescriptor { format: Some(TextureFormat::Rgba8Unorm), ..Default::default() }, "undeclared view_formats");
    expect_validation(&no_alias, &TextureViewDescriptor { usage: Some(TextureUsages::empty()), ..Default::default() }, "empty usage");
    expect_validation(&no_alias, &TextureViewDescriptor { usage: Some(TextureUsages::STORAGE_BINDING), ..Default::default() }, "non-subset usage");
    expect_validation(&no_alias, &TextureViewDescriptor { mip_level_count: Some(0), ..Default::default() }, "zero mip_level_count");
    expect_validation(&no_alias, &TextureViewDescriptor { array_layer_count: Some(0), ..Default::default() }, "zero array_layer_count");
    expect_validation(&no_alias, &TextureViewDescriptor { base_mip_level: 2, ..Default::default() }, "oob base_mip_level");
    expect_validation(&no_alias, &TextureViewDescriptor { base_mip_level: 1, mip_level_count: Some(2), ..Default::default() }, "oob mip_level_count");
    expect_validation(&no_alias, &TextureViewDescriptor { base_mip_level: 1, mip_level_count: Some(u32::MAX), ..Default::default() }, "overflow mip_level_count");
    expect_validation(&no_alias, &TextureViewDescriptor { base_array_layer: 2, ..Default::default() }, "oob base_array_layer");
    expect_validation(&no_alias, &TextureViewDescriptor { base_array_layer: 1, array_layer_count: Some(2), ..Default::default() }, "oob array_layer_count");
    expect_validation(&no_alias, &TextureViewDescriptor { base_array_layer: 1, array_layer_count: Some(u32::MAX), ..Default::default() }, "overflow array_layer_count");
    expect_validation(&no_alias, &TextureViewDescriptor { format: Some(TextureFormat::R64Uint), ..Default::default() }, "unsupported format");

    let subset = no_alias.create_view(&TextureViewDescriptor { usage: Some(TextureUsages::TEXTURE_BINDING), ..Default::default() });
    assert!(subset.raw.raw.raw.is_some());
    assert_eq!(subset.raw.raw.usage, TextureUsages::TEXTURE_BINDING);

    // 3D textures expose a single array layer (`layers == 1`).
    let tex3d = device.create_texture(&exports::TextureDescriptor {
        label: Some("tex3d"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D3,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    assert!(tex3d.create_view(&TextureViewDescriptor::default()).raw.raw.raw.is_some());
    expect_validation(&tex3d, &TextureViewDescriptor { base_array_layer: 1, ..Default::default() }, "3D base_array_layer");

    // Injected `TEXTURE_VIEW` fault reports OutOfMemory and leaves subsequent calls working.
    let aliasable = device.create_texture(&exports::TextureDescriptor {
        label: Some("aliasable"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[TextureFormat::Rgba8Unorm],
    });
    device.0.shared.set_faults(super::super::device::fault::TEXTURE_VIEW);
    let oom_scope = device.push_error_scope(ErrorFilter::OutOfMemory);
    let failed = aliasable.create_view(&TextureViewDescriptor { format: Some(TextureFormat::Rgba8Unorm), ..Default::default() });
    assert!(failed.raw.raw.raw.is_none());
    assert!(rune_core::task::block_on(oom_scope.pop()).is_some(), "expected OOM from injected TEXTURE_VIEW fault");
    assert!(aliasable.create_view(&TextureViewDescriptor { format: Some(TextureFormat::Rgba8Unorm), ..Default::default() }).raw.raw.raw.is_some());

    // Incompatible view_formats declared at texture creation are rejected.
    let bad_vf_scope = device.push_error_scope(ErrorFilter::Validation);
    let bad_vf_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("bad_vf"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[TextureFormat::Bgra8Unorm],
    });
    assert!(bad_vf_tex.raw.raw.raw.is_none());
    assert!(rune_core::task::block_on(bad_vf_scope.pop()).is_some());

    // Dimension, cube, and multisample validation (must report Validation without panicking).
    let d1 = device.create_texture(&exports::TextureDescriptor {
        label: Some("d1"), size: Extent3d { width: 4, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D1,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    assert!(d1.create_view(&TextureViewDescriptor::default()).raw.raw.raw.is_some());
    expect_validation(&d1, &TextureViewDescriptor { dimension: Some(TextureViewDimension::D2), ..Default::default() }, "D1 as D2");
    expect_validation(&d1, &TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }, "D1 as Cube");
    expect_validation(&tex3d, &TextureViewDescriptor { dimension: Some(TextureViewDimension::D2), ..Default::default() }, "D3 as D2");
    let d2_default = no_alias.create_view(&TextureViewDescriptor { dimension: Some(TextureViewDimension::D2), ..Default::default() });
    assert!(d2_default.raw.raw.raw.is_some());
    assert_eq!(d2_default.raw.raw.range.layers, 1);
    expect_validation(&no_alias, &TextureViewDescriptor { dimension: Some(TextureViewDimension::D2), array_layer_count: Some(2), ..Default::default() }, "2-layer D2 count=2");
    expect_validation(&no_alias, &TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }, "2-layer Cube");
    expect_validation(&no_alias, &TextureViewDescriptor { dimension: Some(TextureViewDimension::CubeArray), ..Default::default() }, "2-layer CubeArray");
    let sq_4 = device.create_texture(&exports::TextureDescriptor {
        label: Some("sq_4"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    expect_validation(&sq_4, &TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }, "4-layer Cube default=6");
    let rect_cube = device.create_texture(&exports::TextureDescriptor {
        label: Some("rect_cube"), size: Extent3d { width: 8, height: 4, depth_or_array_layers: 6 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    expect_validation(&rect_cube, &TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }, "non-square Cube");
    expect_validation(&rect_cube, &TextureViewDescriptor { dimension: Some(TextureViewDimension::CubeArray), ..Default::default() }, "non-square CubeArray");
    let sq_cube = device.create_texture(&exports::TextureDescriptor {
        label: Some("sq_cube"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 6 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    assert!(sq_cube.create_view(&TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }).raw.raw.raw.is_some());
    expect_validation(&sq_cube, &TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), array_layer_count: Some(4), ..Default::default() }, "6-layer Cube count=4");
    assert!(sq_cube.create_view(&TextureViewDescriptor { dimension: Some(TextureViewDimension::CubeArray), ..Default::default() }).raw.raw.raw.is_some());
    let msaa = device.create_texture(&exports::TextureDescriptor {
        label: Some("msaa"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 4, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    assert!(msaa.create_view(&TextureViewDescriptor::default()).raw.raw.raw.is_some());
    expect_validation(&msaa, &TextureViewDescriptor { dimension: Some(TextureViewDimension::D2Array), ..Default::default() }, "MSAA as D2Array");
    expect_validation(&msaa, &TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }, "MSAA as Cube");
    expect_validation(&msaa, &TextureViewDescriptor { dimension: Some(TextureViewDimension::D3), ..Default::default() }, "MSAA as D3");

    // DepthOnly / StencilOnly / Plane0 rejected on color formats (even when format is None or Some(t.format)).
    expect_validation(&no_alias, &TextureViewDescriptor { aspect: TextureAspect::StencilOnly, ..Default::default() }, "color StencilOnly");
    expect_validation(&no_alias, &TextureViewDescriptor { aspect: TextureAspect::StencilOnly, format: Some(TextureFormat::Rgba8UnormSrgb), ..Default::default() }, "color StencilOnly same fmt");
    expect_validation(&no_alias, &TextureViewDescriptor { aspect: TextureAspect::DepthOnly, ..Default::default() }, "color DepthOnly");
    expect_validation(&no_alias, &TextureViewDescriptor { aspect: TextureAspect::Plane0, ..Default::default() }, "color Plane0");

    // Incompatible format rejected even when PixelFormatView is already set via view_formats.
    expect_validation(&aliasable, &TextureViewDescriptor { format: Some(TextureFormat::Bgra8Unorm), ..Default::default() }, "incompatible Bgra8Unorm alias");
    expect_validation(&aliasable, &TextureViewDescriptor { format: Some(TextureFormat::Rgba8Uint), ..Default::default() }, "incompatible Rgba8Uint alias");

    // Imported texture with PixelFormatView set still rejects undeclared format, and reports errors via device shared;
    // imported 3D texture keeps layers == 1 and rejects base_array_layer >= 1.
    let raw_2d_desc = MTLTextureDescriptor::new();
    raw_2d_desc.set_texture_type(MTLTextureType::Type2D);
    raw_2d_desc.set_pixel_format(MTLPixelFormat::RGBA8Unorm_sRGB);
    raw_2d_desc.set_usage(MTLTextureUsage::ShaderRead | MTLTextureUsage::PixelFormatView);
    raw_2d_desc.set_storage_mode(MTLStorageMode::Private);
    // SAFETY: nonzero 2D dimensions within Metal limits.
    unsafe { raw_2d_desc.set_width(4); raw_2d_desc.set_height(4); }
    let raw_2d = device.raw_metal_device().new_texture_with_descriptor(&raw_2d_desc).expect("raw 2d");
    let imported_2d = device.texture_from_metal(raw_2d, &exports::TextureDescriptor {
        label: Some("imp_2d"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[TextureFormat::Rgba8UnormSrgb],
    }, Arc::new(()));
    expect_validation(&imported_2d, &TextureViewDescriptor { format: Some(TextureFormat::Rgba8Unorm), ..Default::default() }, "undeclared alias with PixelFormatView");
    let raw_3d_desc = MTLTextureDescriptor::new();
    raw_3d_desc.set_texture_type(MTLTextureType::Type3D);
    raw_3d_desc.set_pixel_format(MTLPixelFormat::RGBA8Unorm);
    raw_3d_desc.set_usage(MTLTextureUsage::ShaderRead);
    raw_3d_desc.set_storage_mode(MTLStorageMode::Private);
    // SAFETY: nonzero 3D dimensions within Metal limits.
    unsafe { raw_3d_desc.set_width(4); raw_3d_desc.set_height(4); raw_3d_desc.set_depth(4); }
    let raw_3d = device.raw_metal_device().new_texture_with_descriptor(&raw_3d_desc).expect("raw 3d");
    let imported_3d = device.texture_from_metal(raw_3d, &exports::TextureDescriptor {
        label: Some("imp_3d"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D3,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    }, Arc::new(()));
    assert!(imported_3d.create_view(&TextureViewDescriptor::default()).raw.raw.raw.is_some());
    expect_validation(&imported_3d, &TextureViewDescriptor { base_array_layer: 1, ..Default::default() }, "imported 3D base_array_layer");
    // Imported textures clamp overstated mip/layer counts to the real MTLTexture (and scale TypeCube arrayLength by 6 faces).
    let raw_1x1 = device.raw_metal_device().new_texture_with_descriptor(&raw_2d_desc).expect("raw 1x1");
    let clamped = device.texture_from_metal(raw_1x1, &exports::TextureDescriptor {
        label: Some("imp_clamped"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 4 },
        mip_level_count: 4, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    }, Arc::new(()));
    assert_eq!((clamped.mip_level_count(), clamped.depth_or_array_layers()), (1, 1));
    expect_validation(&clamped, &TextureViewDescriptor { base_mip_level: 1, ..Default::default() }, "clamped imported mip");
    expect_validation(&clamped, &TextureViewDescriptor { base_array_layer: 1, ..Default::default() }, "clamped imported layer");
    let raw_cube_desc = MTLTextureDescriptor::new();
    raw_cube_desc.set_texture_type(MTLTextureType::TypeCube);
    raw_cube_desc.set_pixel_format(MTLPixelFormat::RGBA8Unorm);
    raw_cube_desc.set_usage(MTLTextureUsage::ShaderRead);
    raw_cube_desc.set_storage_mode(MTLStorageMode::Private);
    // SAFETY: nonzero square cube dimensions within Metal limits.
    unsafe { raw_cube_desc.set_width(4); raw_cube_desc.set_height(4); }
    let raw_cube = device.raw_metal_device().new_texture_with_descriptor(&raw_cube_desc).expect("raw cube");
    let imported_cube = device.texture_from_metal(raw_cube, &exports::TextureDescriptor {
        label: Some("imp_cube"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 6 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    }, Arc::new(()));
    assert!(imported_cube.create_view(&TextureViewDescriptor { dimension: Some(TextureViewDimension::Cube), ..Default::default() }).raw.raw.raw.is_some());
    expect_validation(&imported_cube, &TextureViewDescriptor { dimension: Some(TextureViewDimension::D2), base_array_layer: 6, ..Default::default() }, "imported Cube face 6 oob");

    // Invalid parent silently produces an invalid view without emitting errors.
    let bad_scope = device.push_error_scope(ErrorFilter::Validation);
    let invalid = device.create_texture(&exports::TextureDescriptor {
        label: Some("invalid_parent"), size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::R64Uint, usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    assert!(rune_core::task::block_on(bad_scope.pop()).is_some());
    let quiet_val = device.push_error_scope(ErrorFilter::Validation);
    let quiet_oom = device.push_error_scope(ErrorFilter::OutOfMemory);
    let orphan = invalid.create_view(&TextureViewDescriptor::default());
    assert!(orphan.raw.raw.raw.is_none());
    assert!(rune_core::task::block_on(quiet_oom.pop()).is_none());
    assert!(rune_core::task::block_on(quiet_val.pop()).is_none());
}

#[test]
fn is_color_renderable_rejects_non_renderable_and_non_color_formats() {
    use crate::types::{AstcBlock, AstcChannel, Features};
    use super::pipeline_direct::is_color_renderable;

    for fmt in [
        TextureFormat::R8Snorm, TextureFormat::Rg8Snorm, TextureFormat::Rgba8Snorm,
        TextureFormat::R16Snorm, TextureFormat::Rg16Snorm, TextureFormat::Rgba16Snorm,
        TextureFormat::R16Unorm, TextureFormat::Rg16Unorm, TextureFormat::Rgba16Unorm,
        TextureFormat::Rgb9e5Ufloat, TextureFormat::R64Uint, TextureFormat::Stencil8,
        TextureFormat::Depth16Unorm, TextureFormat::Depth24Plus, TextureFormat::Depth24PlusStencil8,
        TextureFormat::Depth32Float, TextureFormat::Depth32FloatStencil8,
        TextureFormat::Bc1RgbaUnorm, TextureFormat::Bc7RgbaUnormSrgb,
        TextureFormat::Etc2Rgb8Unorm, TextureFormat::EacR11Unorm,
        TextureFormat::Astc { block: AstcBlock::B4x4, channel: AstcChannel::Unorm },
        TextureFormat::NV12, TextureFormat::P010,
    ] {
        assert!(!is_color_renderable(fmt, Features::all()), "{fmt:?} must not be color-renderable");
    }
    assert!(!is_color_renderable(TextureFormat::Rg11b10Ufloat, Features::empty()));
    assert!(is_color_renderable(TextureFormat::Rg11b10Ufloat, Features::RG11B10UFLOAT_RENDERABLE));
    for fmt in [
        TextureFormat::R8Unorm, TextureFormat::Rg8Unorm, TextureFormat::Rgba8Unorm,
        TextureFormat::Rgba8UnormSrgb, TextureFormat::Bgra8Unorm, TextureFormat::Bgra8UnormSrgb,
        TextureFormat::Rgb10a2Unorm, TextureFormat::Rgba16Float, TextureFormat::R32Float,
        TextureFormat::Rgba32Float, TextureFormat::Rgba8Uint,
    ] {
        assert!(is_color_renderable(fmt, Features::empty()), "{fmt:?} must be color-renderable");
    }
}

#[test]
fn bind_group_identity_smallbuf_spill_and_mapped_submit_reject() {
    use crate::types::{BindGroupLayoutEntry as E, BindingType as B, BufferBindingType as BB, ShaderStages as S, TextureSampleType as TS, TextureViewDimension as D};
    let Some((dev, q)) = open_metal() else { return };
    let bufs: Vec<_> = (0..5).map(|i| dev.create_buffer(&BufferDescriptor { label: None, size: 16, usage: BufferUsages::STORAGE | BufferUsages::COPY_DST, mapped_at_creation: i == 4 })).collect();
    let (tv, rv) = { let t = |u| dev.create_texture(&exports::TextureDescriptor { label: None, size: Extent3d { width: 2, height: 2, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm, usage: u, view_formats: &[] }); (t(TextureUsages::TEXTURE_BINDING).create_view(&TextureViewDescriptor::default()), t(TextureUsages::RENDER_ATTACHMENT).create_view(&TextureViewDescriptor::default())) };
    let le: Vec<_> = (0..5).map(|i| E { binding: i, visibility: S::COMPUTE, ty: B::Buffer { ty: BB::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }, count: None }).chain((5..10).map(|i| E { binding: i, visibility: S::COMPUTE, ty: B::Texture { sample_type: TS::Float { filterable: true }, view_dimension: D::D2, multisampled: false }, count: None })).collect();
    let bgl = dev.create_bind_group_layout(&exports::BindGroupLayoutDescriptor { label: None, entries: &le }); let ents: Vec<_> = bufs.iter().enumerate().map(|(i, b)| exports::BindGroupEntry { binding: i as u32, resource: b.as_entire_binding() }).chain((5..10).map(|i| exports::BindGroupEntry { binding: i, resource: exports::BindingResource::TextureView(&tv) })).collect();
    let mk = |n| dev.create_bind_group(&exports::BindGroupDescriptor { label: None, layout: &bgl, entries: &ents[..n] }); let (bg, bg2) = (mk(10), mk(10)); let (bg_c, g) = (bg.clone(), bg.raw.as_ref().expect("group"));
    assert!(bg == bg_c && bg != bg2 && Arc::ptr_eq(g, bg_c.raw.as_ref().expect("clone")) && core::mem::size_of::<exports::BindGroup>() == core::mem::size_of::<Option<Arc<()>>>() && !g.invalid && g.bound_buffers.spilled() && g.bound_buffers.len() == 5 && g.sizes.spilled() && g.sizes.len() == 5 && g.stages[2].buffers.spilled() && g.stages[2].buffers.len() == 5 && g.stages[2].textures.spilled() && g.stages[2].textures.len() == 5);
    let sc = dev.push_error_scope(ErrorFilter::Validation); let bad = mk(9); assert!(rune_core::task::block_on(sc.pop()).is_some() && bad.raw.as_ref().is_some_and(|r| r.invalid && r.bound_buffers.is_empty() && !r.bound_buffers.spilled()));
    let (mut e1, s1) = (dev.create_command_encoder(&CommandEncoderDescriptor::default()), dev.push_error_scope(ErrorFilter::Validation)); e1.begin_compute_pass(&exports::ComputePassDescriptor::default()).set_bind_group(0, &bg, &[]); assert!(q.submit([e1.finish()]).index == 0 && rune_core::task::block_on(s1.pop()).is_some());
    let (mut e2, s2) = (dev.create_command_encoder(&CommandEncoderDescriptor::default()), dev.push_error_scope(ErrorFilter::Validation)); e2.begin_render_pass(&exports::RenderPassDescriptor { color_attachments: &[Some(exports::RenderPassColorAttachment { view: &rv, depth_slice: None, resolve_target: None, ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store } })], ..Default::default() }).set_bind_group(0, &bg, &[]); assert!(q.submit([e2.finish()]).index == 0 && rune_core::task::block_on(s2.pop()).is_some());
}
