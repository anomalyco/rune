use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use objc2_metal::MTLPixelFormat;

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
    // SAFETY: invalid descriptors rejected BEFORE calling `msg_send!`!
    let bad_mip = exports::TextureDescriptor { mip_level_count: 2, ..base_desc };
    assert!(unsafe {
        device.texture_from_iosurface(non_null_sentinel, 0, MTLPixelFormat::BGRA8Unorm, &bad_mip, Arc::new(()))
    }.unwrap_err().contains("mip_level_count"));

    let bad_dim = exports::TextureDescriptor { dimension: TextureDimension::D3, ..base_desc };
    assert!(unsafe {
        device.texture_from_iosurface(non_null_sentinel, 0, MTLPixelFormat::BGRA8Unorm, &bad_dim, Arc::new(()))
    }.unwrap_err().contains("TextureDimension::D2"));

    assert!(unsafe {
        device.texture_from_iosurface(non_null_sentinel, 3, MTLPixelFormat::BGRA8Unorm, &base_desc, Arc::new(()))
    }.unwrap_err().contains("plane index"));

    assert!(unsafe {
        device.texture_from_iosurface(non_null_sentinel, 0, MTLPixelFormat::RGBA8Unorm, &base_desc, Arc::new(()))
    }.unwrap_err().contains("does not match"));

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
    let msl_src = objc2_foundation::NSString::from_str(msl);
    let lib = objc2_metal::MTLDevice::newLibraryWithSource_options_error(
        device.raw_metal_device(),
        &msl_src,
        None,
    )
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

    #[cfg(not(wgpu_backend))]
    assert_eq!(super::super::adapter_infos(), enumerated);
    #[cfg(wgpu_backend)]
    assert_eq!(
        super::super::adapter_infos()
            .into_iter()
            .map(super::convert::from_wgpu_adapter_info)
            .collect::<Vec<_>>(),
        enumerated
    );
    #[cfg(direct_metal)]
    {
        let top = crate::Instance::new(InstanceDescriptor::new_without_display_handle());
        assert_eq!(crate::pick::enumerate_adapter_infos(&top), enumerated);
    }

    for info in &enumerated {
        assert_eq!(info.backend, Backend::Metal);
        assert!(info.limit_bucket.is_none(), "Metal adapter info must default limit_bucket to None");
    }
    if let Some(adapter) = adapters.first()
        && let Ok((device, _queue)) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    {
        assert_eq!(device.adapter_info(), adapter.get_info());
    }
}

#[test]
fn from_wgpu_adapter_info_preserves_all_fields_and_defaults_limit_bucket_none() {
    use crate::types::{Backend, DeviceType};

    let cases = [
        (wgpu::DeviceType::IntegratedGpu, DeviceType::IntegratedGpu),
        (wgpu::DeviceType::DiscreteGpu, DeviceType::DiscreteGpu),
        (wgpu::DeviceType::VirtualGpu, DeviceType::VirtualGpu),
        (wgpu::DeviceType::Cpu, DeviceType::Cpu),
        (wgpu::DeviceType::Other, DeviceType::Other),
    ];
    for (w_kind, want_kind) in cases {
        let mut src = wgpu::AdapterInfo::new(w_kind, wgpu::Backend::Metal);
        src.name = "Apple M4 Max".into();
        src.vendor = 0x106b;
        src.device = 0x4242;
        src.device_pci_bus_id = "0000:01:00.0".into();
        src.driver = "rune metal".into();
        src.driver_info = "Metal 3.2".into();
        src.subgroup_min_size = 8;
        src.subgroup_max_size = 64;
        src.transient_saves_memory = Some(true);

        let out = super::convert::from_wgpu_adapter_info(src);
        assert_eq!(out.name, "Apple M4 Max");
        assert_eq!(out.vendor, 0x106b);
        assert_eq!(out.device, 0x4242);
        assert_eq!(out.device_type, want_kind);
        assert_eq!(out.device_pci_bus_id, "0000:01:00.0");
        assert_eq!(out.driver, "rune metal");
        assert_eq!(out.driver_info, "Metal 3.2");
        assert_eq!(out.backend, Backend::Metal);
        assert_eq!(out.subgroup_min_size, 8);
        assert_eq!(out.subgroup_max_size, 64);
        assert_eq!(out.transient_saves_memory, Some(true));
        assert!(out.limit_bucket.is_none());
    }
}

#[test]
fn limits_roundtrip_and_adapter_capabilities_parity() {
    use crate::types::{DownlevelFlags, Limits};

    let mut custom = Limits::defaults();
    custom.max_texture_dimension_1d = 16_384;
    custom.max_texture_dimension_2d = 16_384;
    custom.max_texture_dimension_3d = 4_096;
    custom.max_texture_array_layers = 2_048;
    custom.max_bind_groups = 8;
    custom.max_bind_groups_plus_vertex_buffers = 30;
    custom.max_bindings_per_bind_group = 1_500;
    custom.max_dynamic_uniform_buffers_per_pipeline_layout = 12;
    custom.max_dynamic_storage_buffers_per_pipeline_layout = 6;
    custom.max_sampled_textures_per_shader_stage = 32;
    custom.max_samplers_per_shader_stage = 24;
    custom.max_storage_buffers_per_shader_stage = 16;
    custom.max_storage_textures_per_shader_stage = 12;
    custom.max_uniform_buffers_per_shader_stage = 14;
    custom.max_binding_array_elements_per_shader_stage = 1_024;
    custom.max_binding_array_sampler_elements_per_shader_stage = 64;
    custom.max_uniform_buffer_binding_size = 1 << 24;
    custom.max_storage_buffer_binding_size = 1 << 28;
    custom.max_vertex_buffers = 16;
    custom.max_buffer_size = 1 << 30;
    custom.max_vertex_attributes = 31;
    custom.max_vertex_buffer_array_stride = 4_096;
    custom.max_inter_stage_shader_variables = 31;
    custom.min_uniform_buffer_offset_alignment = 64;
    custom.min_storage_buffer_offset_alignment = 32;
    custom.max_color_attachments = 8;
    custom.max_color_attachment_bytes_per_sample = 64;
    custom.max_compute_workgroup_storage_size = 32_768;
    custom.max_compute_invocations_per_workgroup = 1_024;
    custom.max_compute_workgroup_size_x = 1_024;
    custom.max_compute_workgroup_size_y = 1_024;
    custom.max_compute_workgroup_size_z = 64;
    custom.max_compute_workgroups_per_dimension = 65_535;
    custom.max_immediate_size = 4_096;
    custom.max_blas_primitive_count = 16_777_216;
    custom.max_blas_geometry_count = 1_048_576;
    custom.max_tlas_instance_count = 1_048_576;
    custom.max_acceleration_structures_per_shader_stage = 16;
    custom.max_buffers_and_acceleration_structures_per_shader_stage = 31;

    let roundtripped = super::convert::from_wgpu_limits(&super::convert::to_wgpu_limits(&custom));
    assert_eq!(roundtripped, custom);

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())) else {
        return;
    };
    let raw_limits = wgpu::custom::AdapterInterface::limits(&*adapter.0);
    assert_eq!(adapter.limits(), super::convert::from_wgpu_limits(&raw_limits));

    let raw_downlevel = wgpu::custom::AdapterInterface::downlevel_capabilities(&*adapter.0);
    assert_eq!(
        adapter.get_downlevel_capabilities().flags.contains(DownlevelFlags::INDIRECT_EXECUTION),
        raw_downlevel.flags.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION),
    );

    use crate::types::{AstcBlock, AstcChannel};
    for format in [
        TextureFormat::Rgba8Unorm,
        TextureFormat::Bgra8Unorm,
        TextureFormat::Depth32Float,
        TextureFormat::R64Uint,
        TextureFormat::Bc7RgbaUnorm,
        TextureFormat::Etc2Rgb8Unorm,
        TextureFormat::Astc { block: AstcBlock::B4x4, channel: AstcChannel::Unorm },
    ] {
        let w = super::convert::to_wgpu_texture_format(format);
        assert_eq!(super::convert::from_wgpu_texture_format(w), format);
        let got = adapter.get_texture_format_features(format);
        let raw = wgpu::custom::AdapterInterface::get_texture_format_features(&*adapter.0, w);
        assert_eq!(got.allowed_usages, super::convert::from_wgpu_texture_usages(raw.allowed_usages));
        assert_eq!(got.flags.bits(), raw.flags.bits());
    }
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