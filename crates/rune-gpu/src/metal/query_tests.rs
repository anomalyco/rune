//! Live macOS Metal GPU tests for occlusion queries, pass-boundary / between-pass / in-pass
//! timestamp queries, counter-sampling feature gating, and presentation timestamps (#4574).

use std::sync::{Arc, Mutex};

use super::device::fault;
use super::*;

const SIZE: u32 = 16;

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(super::custom_test::instance().request_adapter(&Default::default()))
        .expect("native Metal adapter")
}

fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(descriptor);
    rune_core::task::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

fn device_with(adapter: &wgpu::Adapter, required_features: wgpu::Features) -> (wgpu::Device, wgpu::Queue) {
    let desc = wgpu::DeviceDescriptor {
        required_features,
        required_limits: adapter.limits(),
        ..Default::default()
    };
    rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal device")
}

fn watch_loss(device: &wgpu::Device) -> Arc<Mutex<Vec<String>>> {
    let lost = Arc::new(Mutex::new(Vec::new()));
    let slot = Arc::clone(&lost);
    device.set_device_lost_callback(move |reason, message| {
        slot.lock().unwrap().push(format!("{reason:?}: {message}"));
    });
    lost
}

fn read_bytes(device: &wgpu::Device, queue: &wgpu::Queue, src: &wgpu::Buffer, len: u64) -> Vec<u8> {
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: len,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(src, 0, &staging, 0, len);
    queue.submit([enc.finish()]);
    let slice = staging.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let out = slice.get_mapped_range().unwrap().to_vec();
    staging.unmap();
    out
}

fn decode_u64_le(bytes: &[u8]) -> Vec<u64> {
    bytes
        .chunks_exact(8)
        .map(|chunk| u64::from_le_bytes(chunk.try_into().unwrap()))
        .collect()
}

fn render_tex(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

const OCCLUSION_WGSL: &str = r#"
@vertex fn vs(@location(0) pos: vec3<f32>) -> @builtin(position) vec4<f32> {
    return vec4<f32>(pos, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.25, 0.25, 1.0);
}
"#;

fn occlusion_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("occlusion"),
        source: wgpu::ShaderSource::Wgsl(OCCLUSION_WGSL.into()),
    });
    let attrs = [wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x3,
        offset: 0,
        shader_location: 0,
    }];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("occlusion"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: 12,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &attrs,
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn quad_at(x0: f32, y0: f32, x1: f32, y1: f32, z: f32) -> [[f32; 3]; 6] {
    [
        [x0, y0, z],
        [x1, y0, z],
        [x1, y1, z],
        [x0, y0, z],
        [x1, y1, z],
        [x0, y1, z],
    ]
}

fn run_occlusion_scene(device: &wgpu::Device, queue: &wgpu::Queue) -> (Vec<u64>, Vec<u64>, Vec<u8>) {
    let pipeline = occlusion_pipeline(device);
    let mut verts = Vec::with_capacity(24);
    // 0: full-screen occluder at z = 0.5 (visible)
    verts.extend_from_slice(&quad_at(-1.0, -1.0, 1.0, 1.0, 0.5));
    // 1: smaller quad behind occluder at z = 0.8 (depth-occluded)
    verts.extend_from_slice(&quad_at(-0.5, -0.5, 0.5, 0.5, 0.8));
    // 2: smaller quad in front of occluder at z = 0.2 (visible)
    verts.extend_from_slice(&quad_at(-0.5, -0.5, 0.5, 0.5, 0.2));
    // 3: off-screen quad outside clip space (culled / occluded)
    verts.extend_from_slice(&quad_at(2.0, 2.0, 3.0, 3.0, 0.1));

    let vbuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("occ_verts"),
        size: std::mem::size_of_val(verts.as_slice()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&vbuf, 0, bytemuck::cast_slice(&verts));

    let color = render_tex(device, wgpu::TextureFormat::Rgba8Unorm);
    let depth = render_tex(device, wgpu::TextureFormat::Depth32Float);
    let color_view = color.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());

    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("occ_set"),
        ty: wgpu::QueryType::Occlusion,
        count: 4,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("occ_resolve"),
        size: 512,
        usage: wgpu::BufferUsages::QUERY_RESOLVE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let sentinel = [0xAAu8; 512];
    queue.write_buffer(&resolve, 0, &sentinel);

    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("occ_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: Some(&queries),
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        for i in 0..4u32 {
            pass.begin_occlusion_query(i);
            let start = i * 6;
            pass.draw(start..start + 6, 0..1);
            pass.end_occlusion_query();
        }
    }
    // Resolve at 256-byte offset, plus empty boundary resolves that must leave guard bytes alone.
    enc.resolve_query_set(&queries, 0..4, &resolve, 256);
    enc.resolve_query_set(&queries, 0..0, &resolve, 0);
    enc.resolve_query_set(&queries, 4..4, &resolve, 512);
    queue.submit([enc.finish()]);
    let raw = read_bytes(device, queue, &resolve, 512);
    let full = decode_u64_le(&raw[256..288]);

    // Sub-range resolve (queries 1..3) at offset 0.
    let mut enc = device.create_command_encoder(&Default::default());
    enc.resolve_query_set(&queries, 1..3, &resolve, 0);
    queue.submit([enc.finish()]);
    let sub_raw = read_bytes(device, queue, &resolve, 16);
    let sub = decode_u64_le(&sub_raw);

    (full, sub, raw)
}

#[test]
fn presentation_timestamp_matches_wgpu_metal_clock_and_is_monotonic() {
    let native = native_adapter();
    let theirs = wgpu_metal_adapter();

    let t0 = native.get_presentation_timestamp();
    let w0 = theirs.get_presentation_timestamp();
    let t1 = native.get_presentation_timestamp();

    assert!(!t0.is_invalid() && t0.0 > 0, "native timestamp must be non-zero: {t0:?}");
    assert!(t1.0 >= t0.0, "presentation timestamps must be monotonic: {t0:?} -> {t1:?}");
    // Both use mach_absolute_time scaled to nanoseconds; adjacent reads sit well within 100 ms.
    let skew_ns = t0.0.abs_diff(w0.0);
    assert!(
        skew_ns < 100_000_000,
        "native {t0:?} and wgpu-hal {w0:?} must share mach_absolute_time clock (skew {skew_ns} ns)",
    );
}

#[test]
fn adapter_query_features_and_timestamp_period_match_hardware_probe() {
    let native = native_adapter();
    let theirs = wgpu_metal_adapter();
    let (device, queue) = device_with(&native, wgpu::Features::empty());
    let (_, wgpu_queue) = device_with(&theirs, wgpu::Features::empty());

    let raw = &device.as_custom::<super::MetalDevice>().expect("native raw MTLDevice").shared.device;
    let caps = query::probe_counter_caps(raw);
    let features = native.features();

    assert_eq!(features.contains(wgpu::Features::TIMESTAMP_QUERY), caps.timestamp_stage);
    assert_eq!(
        features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
        caps.timestamp_stage,
    );
    assert_eq!(
        features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES),
        caps.timestamp_stage && caps.draw_boundary && caps.dispatch_boundary,
    );
    assert!(
        !features.contains(wgpu::Features::PIPELINE_STATISTICS_QUERY),
        "PIPELINE_STATISTICS_QUERY must stay honestly unadvertised on Metal",
    );
    assert_eq!(queue.get_timestamp_period(), wgpu_queue.get_timestamp_period());
}

#[test]
fn occlusion_queries_distinguish_visible_and_occluded_draws_matching_wgpu() {
    let native = native_adapter();
    let theirs = wgpu_metal_adapter();
    let (device, queue) = device_with(&native, wgpu::Features::empty());
    let (wgpu_dev, wgpu_q) = device_with(&theirs, wgpu::Features::empty());
    let lost = watch_loss(&device);

    let (full, sub, raw) = run_occlusion_scene(&device, &queue);
    let (wgpu_full, wgpu_sub, _) = run_occlusion_scene(&wgpu_dev, &wgpu_q);

    assert!(raw[..256].iter().all(|&b| b == 0xAA), "bytes before 256-byte offset untouched");
    assert!(raw[288..].iter().all(|&b| b == 0xAA), "bytes after resolved range untouched");
    assert_eq!(full, [1, 0, 1, 0], "expected [visible, occluded, visible, culled]");
    assert_eq!(sub, [0, 1], "expected sub-range [occluded, visible]");
    assert_eq!(full, wgpu_full, "native Metal must match wgpu Metal occlusion results");
    assert_eq!(sub, wgpu_sub, "native Metal must match wgpu Metal sub-range results");
    assert!(lost.lock().unwrap().is_empty(), "device stayed healthy");
}

#[test]
fn occlusion_query_set_reuse_overwrites_visible_slot_with_zero() {
    let native = native_adapter();
    let (device, queue) = device_with(&native, wgpu::Features::empty());
    let pipeline = occlusion_pipeline(&device);
    let mut verts = Vec::with_capacity(12);
    verts.extend_from_slice(&quad_at(-1.0, -1.0, 1.0, 1.0, 0.3));
    verts.extend_from_slice(&quad_at(-0.5, -0.5, 0.5, 0.5, 0.9));
    let vbuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: std::mem::size_of_val(verts.as_slice()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&vbuf, 0, bytemuck::cast_slice(&verts));

    let color = render_tex(&device, wgpu::TextureFormat::Rgba8Unorm);
    let depth = render_tex(&device, wgpu::TextureFormat::Depth32Float);
    let color_view = color.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("reuse_occ"),
        ty: wgpu::QueryType::Occlusion,
        count: 2,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 16,
        usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });

    // Pass 1: slot 0 visible (draws z = 0.3, populates depth buffer).
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            occlusion_query_set: Some(&queries),
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        pass.begin_occlusion_query(0);
        pass.draw(0..6, 0..1);
        pass.end_occlusion_query();
    }
    enc.resolve_query_set(&queries, 0..1, &resolve, 0);
    queue.submit([enc.finish()]);
    assert_eq!(decode_u64_le(&read_bytes(&device, &queue, &resolve, 8)), [1]);

    // Pass 2: reuse slot 0 behind loaded depth (z = 0.9 > 0.3) -> must flip back to 0.
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            occlusion_query_set: Some(&queries),
            ..Default::default()
        });
        pass.set_pipeline(&pipeline);
        pass.set_vertex_buffer(0, vbuf.slice(..));
        pass.begin_occlusion_query(0);
        pass.draw(6..12, 0..1);
        pass.end_occlusion_query();
    }
    enc.resolve_query_set(&queries, 0..1, &resolve, 0);
    queue.submit([enc.finish()]);
    assert_eq!(decode_u64_le(&read_bytes(&device, &queue, &resolve, 8)), [0]);
}

#[test]
fn query_validation_and_oom_report_into_error_scopes_without_losing_device() {
    let native = native_adapter();
    let (device, queue) = device_with(&native, wgpu::Features::empty());
    let lost = watch_loss(&device);
    let sh = device.as_custom::<MetalDevice>().unwrap().shared.clone();

    // Count == 0 and count > MAX_QUERIES report Validation.
    for count in [0u32, wgpu::QUERY_SET_MAX_QUERIES + 1] {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let bad = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("bad_count"),
            ty: wgpu::QueryType::Occlusion,
            count,
        });
        assert!(!bad.as_custom::<query::QuerySet>().unwrap().raw.is_valid());
        assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
    }

    // PipelineStatistics reports Validation cleanly (never fakes zeros).
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let ps = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("stats"),
        ty: wgpu::QueryType::PipelineStatistics(wgpu::PipelineStatisticsTypes::VERTEX_SHADER_INVOCATIONS),
        count: 1,
    });
    assert!(!ps.as_custom::<query::QuerySet>().unwrap().raw.is_valid());
    assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));

    // Occlusion buffer OOM reports OutOfMemory and skips safely when used.
    sh.set_faults(fault::OCCLUSION_BUFFER);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let oom_occ = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("oom_occ"),
        ty: wgpu::QueryType::Occlusion,
        count: 4,
    });
    assert!(!oom_occ.as_custom::<query::QuerySet>().unwrap().raw.is_valid());
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));

    let color = render_tex(&device, wgpu::TextureFormat::Rgba8Unorm);
    let view = color.create_view(&Default::default());
    let occ = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("valid_occ"),
        ty: wgpu::QueryType::Occlusion,
        count: 2,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64,
        usage: wgpu::BufferUsages::QUERY_RESOLVE,
        mapped_at_creation: false,
    });

    // Begin/end without occlusion_query_set, OOB, nested begin, double use, double end, unclosed.
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view, resolve_target: None, depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.begin_occlusion_query(0);
        drop(pass);
        assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
    }
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view, resolve_target: None, depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            occlusion_query_set: Some(&occ),
            ..Default::default()
        });
        let s_end = device.push_error_scope(wgpu::ErrorFilter::Validation);
        pass.end_occlusion_query();
        assert!(matches!(rune_core::task::block_on(s_end.pop()), Some(wgpu::Error::Validation { .. })));

        let s_oob = device.push_error_scope(wgpu::ErrorFilter::Validation);
        pass.begin_occlusion_query(2);
        assert!(matches!(rune_core::task::block_on(s_oob.pop()), Some(wgpu::Error::Validation { .. })));

        pass.begin_occlusion_query(0);
        let s_nested = device.push_error_scope(wgpu::ErrorFilter::Validation);
        pass.begin_occlusion_query(1);
        assert!(matches!(rune_core::task::block_on(s_nested.pop()), Some(wgpu::Error::Validation { .. })));
        pass.end_occlusion_query();

        let s_reuse = device.push_error_scope(wgpu::ErrorFilter::Validation);
        pass.begin_occlusion_query(0);
        assert!(matches!(rune_core::task::block_on(s_reuse.pop()), Some(wgpu::Error::Validation { .. })));

        // Leave query 1 unclosed on drop -> Validation error, clean encoder close.
        pass.begin_occlusion_query(1);
        let s_unclosed = device.push_error_scope(wgpu::ErrorFilter::Validation);
        drop(pass);
        assert!(matches!(rune_core::task::block_on(s_unclosed.pop()), Some(wgpu::Error::Validation { .. })));
    }
    // Wrong query type passed to timestamp_writes reports Validation.
    let s_wrong = device.push_error_scope(wgpu::ErrorFilter::Validation);
    drop(enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: None,
        timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
            query_set: &occ,
            beginning_of_pass_write_index: Some(0),
            end_of_pass_write_index: None,
        }),
    }));
    assert!(matches!(rune_core::task::block_on(s_wrong.pop()), Some(wgpu::Error::Validation { .. })));

    // Invalid OOM occlusion set skips cleanly.
    enc.resolve_query_set(&oom_occ, 0..2, &resolve, 0);
    queue.submit([enc.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(lost.lock().unwrap().is_empty(), "device stayed healthy");
}

#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn write_timestamp_between_passes_and_pass_boundaries_resolve_in_order() {
    let adapter = native_adapter();
    let needed = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
    if !adapter.features().contains(needed) {
        eprintln!("skipped: adapter lacks {needed:?} ({:?})", adapter.get_info());
        return;
    }
    let (device, queue) = device_with(&adapter, needed);
    let lost = watch_loss(&device);

    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ts_shaders"),
        source: wgpu::ShaderSource::Wgsl(r#"
            @compute @workgroup_size(1) fn cs() {}
            @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
        "#.into()),
    });
    let cs_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None, layout: None, module: &module, entry_point: Some("cs"),
        compilation_options: Default::default(), cache: None,
    });
    let rp_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None, layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
        multiview_mask: None, cache: None,
    });
    let target = render_tex(&device, wgpu::TextureFormat::Rgba8Unorm);
    let view = target.create_view(&Default::default());
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("ts_between"),
        ty: wgpu::QueryType::Timestamp,
        count: 7,
    });
    let resolve = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ts_resolve"),
        size: 512,
        usage: wgpu::BufferUsages::QUERY_RESOLVE
            | wgpu::BufferUsages::COPY_SRC
            | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&resolve, 0, &[0x55u8; 512]);

    let mut enc = device.create_command_encoder(&Default::default());
    enc.write_timestamp(&queries, 0);
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view, resolve_target: None, depth_slice: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                query_set: &queries,
                beginning_of_pass_write_index: Some(1),
                end_of_pass_write_index: Some(2),
            }),
            ..Default::default()
        });
        pass.set_pipeline(&rp_pipe);
        pass.draw(0..3, 0..1);
    }
    enc.write_timestamp(&queries, 3);
    {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: None,
            timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
                query_set: &queries,
                beginning_of_pass_write_index: Some(4),
                end_of_pass_write_index: Some(5),
            }),
        });
        pass.set_pipeline(&cs_pipe);
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.write_timestamp(&queries, 6);
    enc.resolve_query_set(&queries, 0..7, &resolve, 256);
    queue.submit([enc.finish()]);

    let raw = read_bytes(&device, &queue, &resolve, 512);
    assert!(raw[..256].iter().all(|&b| b == 0x55), "guard bytes before offset untouched");
    assert!(raw[256 + 56..].iter().all(|&b| b == 0x55), "guard bytes after range untouched");
    let ticks = decode_u64_le(&raw[256..256 + 56]);
    for (i, &t) in ticks.iter().enumerate() {
        assert!(t != 0 && t != u64::MAX, "timestamp slot {i} invalid: {ticks:?}");
    }
    assert!(ticks[0] <= ticks[3] && ticks[3] <= ticks[6], "between-pass order: {ticks:?}");
    assert!(ticks[1] <= ticks[2], "render pass boundary order: {ticks:?}");
    assert!(ticks[4] <= ticks[5], "compute pass boundary order: {ticks:?}");
    let elapsed_ms = (ticks[6] - ticks[0]) as f64 * f64::from(queue.get_timestamp_period()) / 1e6;
    assert!(elapsed_ms < 5_000.0, "unexpectedly large timestamp span: {elapsed_ms} ms ({ticks:?})");

    // Validation: wrong query type, out-of-bounds index, equal pass boundary indices, missing feature.
    let occ = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: None, ty: wgpu::QueryType::Occlusion, count: 2,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    let s1 = device.push_error_scope(wgpu::ErrorFilter::Validation);
    enc.write_timestamp(&occ, 0);
    assert!(matches!(rune_core::task::block_on(s1.pop()), Some(wgpu::Error::Validation { .. })));

    let s2 = device.push_error_scope(wgpu::ErrorFilter::Validation);
    enc.write_timestamp(&queries, 7);
    assert!(matches!(rune_core::task::block_on(s2.pop()), Some(wgpu::Error::Validation { .. })));

    let s3 = device.push_error_scope(wgpu::ErrorFilter::Validation);
    drop(enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view, resolve_target: None, depth_slice: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
        })],
        occlusion_query_set: Some(&queries),
        ..Default::default()
    }));
    assert!(matches!(rune_core::task::block_on(s3.pop()), Some(wgpu::Error::Validation { .. })));

    let s4 = device.push_error_scope(wgpu::ErrorFilter::Validation);
    drop(enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: None,
        timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
            query_set: &queries,
            beginning_of_pass_write_index: Some(1),
            end_of_pass_write_index: Some(1),
        }),
    }));
    assert!(matches!(rune_core::task::block_on(s4.pop()), Some(wgpu::Error::Validation { .. })));

    // Calling CommandEncoder::write_timestamp without requesting TIMESTAMP_QUERY_INSIDE_ENCODERS fails.
    let (ts_only_dev, _) = device_with(&adapter, wgpu::Features::TIMESTAMP_QUERY);
    let ts_only_q = ts_only_dev.create_query_set(&wgpu::QuerySetDescriptor {
        label: None, ty: wgpu::QueryType::Timestamp, count: 2,
    });
    let mut enc2 = ts_only_dev.create_command_encoder(&Default::default());
    let s5 = ts_only_dev.push_error_scope(wgpu::ErrorFilter::Validation);
    enc2.write_timestamp(&ts_only_q, 0);
    assert!(matches!(rune_core::task::block_on(s5.pop()), Some(wgpu::Error::Validation { .. })));

    // Transient TIMESTAMP_SCRATCH OOM on stage-boundary-only devices (Apple Silicon) reports OOM and retries.
    let sh = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    if !sh.counter_caps.blit_boundary {
        let (fresh_dev, fresh_q) = device_with(&adapter, needed);
        let fresh_sh = fresh_dev.as_custom::<MetalDevice>().unwrap().shared.clone();
        let fq = fresh_dev.create_query_set(&wgpu::QuerySetDescriptor {
            label: None, ty: wgpu::QueryType::Timestamp, count: 2,
        });
        fresh_sh.set_faults(fault::TIMESTAMP_SCRATCH);
        let oom = fresh_dev.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let mut fe = fresh_dev.create_command_encoder(&Default::default());
        fe.write_timestamp(&fq, 0);
        assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
        // Retry succeeds after transient OOM.
        fe.write_timestamp(&fq, 0);
        fresh_q.submit([fe.finish()]);
        fresh_dev.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    }

    assert!(lost.lock().unwrap().is_empty(), "device stayed healthy");
}

#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn in_pass_timestamps_follow_adapter_feature_advertisement() {
    let adapter = native_adapter();
    if !adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        eprintln!("skipped: adapter lacks TIMESTAMP_QUERY ({:?})", adapter.get_info());
        return;
    }
    let has_in_pass = adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES);
    let required = if has_in_pass {
        wgpu::Features::TIMESTAMP_QUERY
            | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
            | wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES
    } else {
        wgpu::Features::TIMESTAMP_QUERY
    };
    let (device, queue) = device_with(&adapter, required);
    let lost = watch_loss(&device);
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("in_pass_ts"),
        ty: wgpu::QueryType::Timestamp,
        count: 2,
    });
    let target = render_tex(&device, wgpu::TextureFormat::Rgba8Unorm);
    let view = target.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());

    if has_in_pass {
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.write_timestamp(&queries, 0);
        }
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            cp.write_timestamp(&queries, 1);
        }
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: 16,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        enc.resolve_query_set(&queries, 0..2, &resolve, 0);
        queue.submit([enc.finish()]);
        let ticks = decode_u64_le(&read_bytes(&device, &queue, &resolve, 16));
        assert!(ticks[0] != 0 && ticks[1] != 0 && ticks[0] <= ticks[1], "in-pass ticks: {ticks:?}");
    } else {
        let s_rp = device.push_error_scope(wgpu::ErrorFilter::Validation);
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.write_timestamp(&queries, 0);
        }
        assert!(matches!(rune_core::task::block_on(s_rp.pop()), Some(wgpu::Error::Validation { .. })));

        let s_cp = device.push_error_scope(wgpu::ErrorFilter::Validation);
        {
            let mut cp = enc.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            cp.write_timestamp(&queries, 1);
        }
        assert!(matches!(rune_core::task::block_on(s_cp.pop()), Some(wgpu::Error::Validation { .. })));
        queue.submit([enc.finish()]);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    }
    assert!(lost.lock().unwrap().is_empty(), "device stayed healthy");
}