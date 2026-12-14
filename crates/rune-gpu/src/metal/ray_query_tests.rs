//! Live macOS Metal GPU parity tests for native acceleration structures (BLAS & TLAS) and ray
//! queries (`EXPERIMENTAL_RAY_QUERY`) compared against `wgpu`'s Metal backend (#4566).

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLAccelerationStructureInstanceOptions, MTLDevice,
    MTLIndirectAccelerationStructureInstanceDescriptor, MTLPackedFloat3, MTLPackedFloat4x3,
    MTLResourceID,
};
use wgpu::{
    AccelerationStructureFlags as AsFlags, AccelerationStructureGeometryFlags as GeoFlags,
    AccelerationStructureUpdateMode as UpdateMode, BindGroupDescriptor, BindGroupEntry,
    BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingType,
    BlasAABBGeometrySizeDescriptor, BlasAabbGeometry, BlasBuildEntry, BlasGeometries,
    BlasGeometrySizeDescriptors, BlasTriangleGeometry, BlasTriangleGeometrySizeDescriptor,
    BufferDescriptor, BufferUsages, Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor,
    ComputePassDescriptor, ComputePipelineDescriptor, CreateBlasDescriptor, CreateTlasDescriptor,
    DeviceDescriptor, ErrorFilter, ExperimentalFeatures, Extent3d, Features, FragmentState,
    IndexFormat, LoadOp, Operations, PipelineLayoutDescriptor, PollType, PrimitiveState,
    RenderBundleDescriptor, RenderBundleEncoderDescriptor, RenderPassColorAttachment,
    RenderPassDescriptor, RenderPipelineDescriptor, ShaderModuleDescriptor, ShaderSource,
    ShaderStages, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TlasInstance, VertexFormat, VertexState,
};

use super::*;

#[allow(unsafe_code)]
fn experimental_enabled() -> ExperimentalFeatures {
    // SAFETY: Tests exercise `EXPERIMENTAL_RAY_QUERY` on live Metal hardware with validated inputs.
    unsafe { ExperimentalFeatures::enabled() }
}

fn native_adapter() -> wgpu::Adapter {
    rune_core::task::block_on(instance().request_adapter(&Default::default())).expect("native Metal adapter")
}

fn wgpu_metal_adapter() -> wgpu::Adapter {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::METAL;
    let inst = wgpu::Instance::new(desc);
    rune_core::task::block_on(inst.request_adapter(&Default::default())).expect("wgpu Metal adapter")
}

fn rt_device(adapter: &wgpu::Adapter) -> Option<(wgpu::Device, wgpu::Queue)> {
    if !adapter.features().contains(Features::EXPERIMENTAL_RAY_QUERY) {
        return None;
    }
    let desc = DeviceDescriptor {
        label: Some("rt-test"),
        required_features: Features::EXPERIMENTAL_RAY_QUERY,
        required_limits: adapter.limits(),
        experimental_features: experimental_enabled(),
        ..Default::default()
    };
    Some(rune_core::task::block_on(adapter.request_device(&desc)).expect("Metal RT device"))
}

fn upload_buffer(device: &wgpu::Device, queue: &wgpu::Queue, usage: BufferUsages, bytes: &[u8]) -> wgpu::Buffer {
    let size = (bytes.len() as u64).max(4).next_multiple_of(4);
    let buf = device.create_buffer(&BufferDescriptor {
        label: None,
        size,
        usage: usage | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buf, 0, bytes);
    buf
}

fn read_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    let _status = device.poll(PollType::wait_indefinitely()).expect("poll readback");
    let data = slice.get_mapped_range().expect("mapped range").to_vec();
    buffer.unmap();
    data
}

fn read_texture_rgba8(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture) -> Vec<u8> {
    let size = tex.size();
    let unpadded = size.width * 4;
    let row = unpadded.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let staging = device.create_buffer(&BufferDescriptor {
        label: None,
        size: u64::from(row) * u64::from(size.height),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &staging,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(size.height),
            },
        },
        size,
    );
    queue.submit([enc.finish()]);
    let raw = read_buffer(device, &staging);
    let mut out = Vec::with_capacity((unpadded * size.height) as usize);
    for y in 0..size.height as usize {
        let start = y * row as usize;
        out.extend_from_slice(&raw[start..start + unpadded as usize]);
    }
    out
}

const FRAG_RAY_QUERY_WGSL: &str = r#"
enable wgpu_ray_query;

@group(0) @binding(0) var acc: acceleration_structure;

@vertex
fn vs(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(pos[idx], 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = pos.xy / vec2<f32>(16.0, 16.0);
    let origin = vec3<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, -2.0);
    var rq: ray_query;
    rayQueryInitialize(&rq, acc, RayDesc(RAY_FLAG_NONE, 0xFFu, 0.01, 10.0, origin, vec3<f32>(0.0, 0.0, 1.0)));
    rayQueryProceed(&rq);
    let hit = rayQueryGetCommittedIntersection(&rq);
    if hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE {
        let r = f32(hit.instance_custom_data & 0xFFu) / 255.0;
        let g = f32((hit.geometry_index + 1u) * 80u) / 255.0;
        let b = clamp(hit.t / 4.0, 0.0, 1.0);
        return vec4<f32>(r, g, b, 1.0);
    }
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
"#;

const COMPUTE_AABB_WGSL: &str = r#"
enable wgpu_ray_query;

@group(0) @binding(0) var acc: acceleration_structure;
@group(0) @binding(1) var<storage, read_write> out_words: array<u32>;

@compute @workgroup_size(4, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let x = -0.75 + f32(gid.x) * 0.5;
    var rq: ray_query;
    rayQueryInitialize(&rq, acc, RayDesc(RAY_FLAG_NONE, 0xFFu, 0.01, 10.0, vec3<f32>(x, 0.0, -2.0), vec3<f32>(0.0, 0.0, 1.0)));
    while rayQueryProceed(&rq) {
        let cand = rayQueryGetCandidateIntersection(&rq);
        if cand.kind == RAY_QUERY_INTERSECTION_AABB {
            rayQueryGenerateIntersection(&rq, 1.5);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&rq);
    if hit.kind == RAY_QUERY_INTERSECTION_GENERATED {
        out_words[gid.x] = (hit.instance_custom_data << 8u) | (hit.primitive_index + 1u);
    } else {
        out_words[gid.x] = 0u;
    }
}
"#;

fn render_triangle_scene(device: &wgpu::Device, queue: &wgpu::Queue, use_bundle: bool) -> Vec<u8> {
    // Geometry 0: non-indexed triangle covering left half (x in [-0.9, -0.1], z = 0.0)
    let verts0: [[f32; 3]; 3] = [[-0.9, -0.8, 0.0], [-0.1, -0.8, 0.0], [-0.5, 0.8, 0.0]];
    // Geometry 1: Uint16 indexed triangle with first_index = 3 covering top-right (z = 0.5)
    let verts1: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [0.1, 0.1, 0.5],
        [0.9, 0.1, 0.5],
        [0.5, 0.9, 0.5],
    ];
    let indices1: [u16; 6] = [0, 0, 0, 1, 2, 3];
    // Second BLAS: triangle shifted by USE_TRANSFORM matrix into bottom-right (z = 1.0)
    let verts2: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [0.8, 0.0, 0.0], [0.4, 0.7, 0.0]];
    // Column-major MTLPackedFloat4x3 (matches wgpu-hal 30.0.1 Metal transform buffer layout):
    // identity rotation + translation (+0.1, -0.85, +1.0) at offset 16 bytes.
    let mut xform_bytes = vec![0u8; 16];
    let xform_floats: [f32; 12] = [
        1.0, 0.0, 0.0, // col 0
        0.0, 1.0, 0.0, // col 1
        0.0, 0.0, 1.0, // col 2
        0.1, -0.85, 1.0, // col 3 (translation)
    ];
    xform_bytes.extend_from_slice(bytemuck::cast_slice(&xform_floats));

    let vbuf0 = upload_buffer(device, queue, BufferUsages::BLAS_INPUT, bytemuck::cast_slice(&verts0));
    let vbuf1 = upload_buffer(device, queue, BufferUsages::BLAS_INPUT, bytemuck::cast_slice(&verts1));
    let ibuf1 = upload_buffer(device, queue, BufferUsages::BLAS_INPUT, bytemuck::cast_slice(&indices1));
    let vbuf2 = upload_buffer(device, queue, BufferUsages::BLAS_INPUT, bytemuck::cast_slice(&verts2));
    let tbuf2 = upload_buffer(device, queue, BufferUsages::BLAS_INPUT, &xform_bytes);

    let size0 = BlasTriangleGeometrySizeDescriptor {
        vertex_format: VertexFormat::Float32x3,
        vertex_count: 3,
        index_format: None,
        index_count: None,
        flags: GeoFlags::OPAQUE,
    };
    let size1 = BlasTriangleGeometrySizeDescriptor {
        vertex_format: VertexFormat::Float32x3,
        vertex_count: 4,
        index_format: Some(IndexFormat::Uint16),
        index_count: Some(3),
        flags: GeoFlags::OPAQUE,
    };
    let blas_a = device.create_blas(
        &CreateBlasDescriptor { label: Some("blas_a"), flags: AsFlags::PREFER_FAST_TRACE, update_mode: UpdateMode::Build },
        BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size0.clone(), size1.clone()] },
    );
    let blas_b = device.create_blas(
        &CreateBlasDescriptor {
            label: Some("blas_b"),
            flags: AsFlags::PREFER_FAST_TRACE | AsFlags::USE_TRANSFORM,
            update_mode: UpdateMode::Build,
        },
        BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size0.clone()] },
    );
    assert!(blas_a.handle().is_some());
    assert!(blas_b.handle().is_some());

    let mut tlas = device.create_tlas(&CreateTlasDescriptor {
        label: Some("scene_tlas"),
        max_instances: 3,
        flags: AsFlags::PREFER_FAST_TRACE,
        update_mode: UpdateMode::Build,
    });
    let identity: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    tlas[0] = Some(TlasInstance::new(&blas_a, identity, 200, 0xFF));
    tlas[1] = None;
    tlas[2] = Some(TlasInstance::new(&blas_b, identity, 90, 0xFF));

    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("rt_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::AccelerationStructure { vertex_return: false },
            count: None,
        }],
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: Some("rt_bg"),
        layout: &bgl,
        entries: &[BindGroupEntry { binding: 0, resource: tlas.as_binding() }],
    });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("rt_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("frag_rq"),
        source: ShaderSource::Wgsl(FRAG_RAY_QUERY_WGSL.into()),
    });
    let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("rt_pipe"),
        layout: Some(&pl),
        vertex: VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL })],
        }),
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    let target = device.create_texture(&TextureDescriptor {
        label: Some("rt_out"),
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let entry_a = BlasBuildEntry {
        blas: &blas_a,
        geometry: BlasGeometries::TriangleGeometries(vec![
            BlasTriangleGeometry {
                size: &size0,
                vertex_buffer: &vbuf0,
                first_vertex: 0,
                vertex_stride: 12,
                index_buffer: None,
                first_index: None,
                transform_buffer: None,
                transform_buffer_offset: None,
            },
            BlasTriangleGeometry {
                size: &size1,
                vertex_buffer: &vbuf1,
                first_vertex: 0,
                vertex_stride: 12,
                index_buffer: Some(&ibuf1),
                first_index: Some(3),
                transform_buffer: None,
                transform_buffer_offset: None,
            },
        ]),
    };
    let entry_b = BlasBuildEntry {
        blas: &blas_b,
        geometry: BlasGeometries::TriangleGeometries(vec![BlasTriangleGeometry {
            size: &size0,
            vertex_buffer: &vbuf2,
            first_vertex: 0,
            vertex_stride: 12,
            index_buffer: None,
            first_index: None,
            transform_buffer: Some(&tbuf2),
            transform_buffer_offset: Some(16),
        }]),
    };
    enc.build_acceleration_structures([&entry_a, &entry_b], [&tlas]);

    let bundle = use_bundle.then(|| {
        let mut be = device.create_render_bundle_encoder(&RenderBundleEncoderDescriptor {
            label: Some("rt_bundle"),
            color_formats: &[Some(TextureFormat::Rgba8Unorm)],
            depth_stencil: None,
            sample_count: 1,
            multiview: None,
        });
        be.set_pipeline(&pipeline);
        be.set_bind_group(0, &bg, &[]);
        be.draw(0..3, 0..1);
        be.finish(&RenderBundleDescriptor { label: None })
    });

    {
        let mut pass = enc.begin_render_pass(&RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(b) = &bundle {
            pass.execute_bundles([b]);
        } else {
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }
    queue.submit([enc.finish()]);
    read_texture_rgba8(device, queue, &target)
}

fn run_aabb_compute(device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<u32> {
    // 8-byte prefix padding + 2 AABBs with stride 32 bytes (24 bytes box + 8 bytes pad).
    // Box 0 covers x in [-0.9, -0.5], Box 1 covers x in [0.1, 0.9] -> rays 0 and 2/3 hit!
    let mut aabb_bytes = vec![0u8; 8];
    let box0: [f32; 8] = [-0.9, -0.5, -0.5, -0.5, 0.5, 0.5, 0.0, 0.0];
    let box1: [f32; 8] = [0.1, -0.5, -0.5, 0.9, 0.5, 0.5, 0.0, 0.0];
    aabb_bytes.extend_from_slice(bytemuck::cast_slice(&box0));
    aabb_bytes.extend_from_slice(bytemuck::cast_slice(&box1));

    let abuf = upload_buffer(device, queue, BufferUsages::BLAS_INPUT, &aabb_bytes);
    let size = BlasAABBGeometrySizeDescriptor { primitive_count: 2, flags: GeoFlags::empty() };
    let blas = device.create_blas(
        &CreateBlasDescriptor { label: Some("aabb_blas"), flags: AsFlags::PREFER_FAST_TRACE, update_mode: UpdateMode::Build },
        BlasGeometrySizeDescriptors::AABBs { descriptors: vec![size.clone()] },
    );
    let mut tlas = device.create_tlas(&CreateTlasDescriptor {
        label: Some("aabb_tlas"),
        max_instances: 1,
        flags: AsFlags::PREFER_FAST_TRACE,
        update_mode: UpdateMode::Build,
    });
    let identity: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    tlas[0] = Some(TlasInstance::new(&blas, identity, 0x37, 0xFF));

    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("compute_aabb"),
        source: ShaderSource::Wgsl(COMPUTE_AABB_WGSL.into()),
    });
    // Exercises `layout: None` (auto-derived pipeline layout with `acceleration_structure`).
    let pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: Some("aabb_pipe"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let out_buf = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 16,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            BindGroupEntry { binding: 0, resource: tlas.as_binding() },
            BindGroupEntry { binding: 1, resource: out_buf.as_entire_binding() },
        ],
    });

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let entry = BlasBuildEntry {
        blas: &blas,
        geometry: BlasGeometries::AabbGeometries(vec![BlasAabbGeometry {
            size: &size,
            stride: 32,
            aabb_buffer: &abuf,
            primitive_offset: 8,
        }]),
    };
    enc.build_acceleration_structures([&entry], [&tlas]);
    {
        let mut pass = enc.begin_compute_pass(&ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&out_buf, 0, &readback, 0, 16);
    queue.submit([enc.finish()]);
    let bytes = read_buffer(device, &readback);
    bytemuck::cast_slice::<u8, u32>(&bytes).to_vec()
}

#[test]
fn adapter_ray_query_features_limits_and_experimental_gate_match_hardware() {
    assert!(FEATURES.contains(Features::EXPERIMENTAL_RAY_QUERY));
    let adapter = native_adapter();
    let features = adapter.features();
    assert!(!crate::backend::free_features(&adapter).contains(Features::EXPERIMENTAL_RAY_QUERY));

    let (base_dev, _q) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .expect("base Metal device");
    let raw: &ProtocolObject<dyn MTLDevice> = raw_device(&base_dev).expect("native MTLDevice");
    let expected = super::device::probe_raytracing(raw)
        && super::device::msl_version(raw).0 >= crate::ray_query::RAY_QUERY_MIN_MSL;
    assert_eq!(features.contains(Features::EXPERIMENTAL_RAY_QUERY), expected);

    if expected {
        // Requesting EXPERIMENTAL_RAY_QUERY without ExperimentalFeatures::enabled() must fail.
        let rejected = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
            required_features: Features::EXPERIMENTAL_RAY_QUERY,
            required_limits: adapter.limits(),
            experimental_features: ExperimentalFeatures::disabled(),
            ..Default::default()
        }));
        assert!(rejected.is_err(), "experimental feature without opt-in must be rejected");

        let nl = adapter.limits();
        assert_eq!(nl.max_blas_primitive_count, crate::ray_query::MAX_BLAS_PRIMITIVE_COUNT);
        assert_eq!(nl.max_blas_geometry_count, crate::ray_query::MAX_BLAS_GEOMETRY_COUNT);
        assert_eq!(nl.max_tlas_instance_count, crate::ray_query::MAX_TLAS_INSTANCE_COUNT);
        assert_eq!(
            nl.max_acceleration_structures_per_shader_stage,
            crate::ray_query::MAX_ACCELERATION_STRUCTURES_PER_SHADER_STAGE,
        );
    }
}

#[test]
fn fragment_ray_query_triangles_and_bundle_match_wgpu_for_both_residency_paths() {
    let native = native_adapter();
    let Some((ndev, nq)) = rt_device(&native) else {
        eprintln!("skipped: Metal adapter lacks EXPERIMENTAL_RAY_QUERY");
        return;
    };
    let wgpu_ad = wgpu_metal_adapter();
    let Some((wdev, wq)) = rt_device(&wgpu_ad) else {
        eprintln!("skipped: wgpu Metal adapter lacks EXPERIMENTAL_RAY_QUERY (macOS < 15)");
        let native_px = render_triangle_scene(&ndev, &nq, false);
        assert!(native_px.chunks_exact(4).any(|p| p[0] > 0), "expected triangle hits on native Metal");
        return;
    };

    let expected = render_triangle_scene(&wdev, &wq, false);
    assert!(expected.chunks_exact(4).any(|p| p[0] == 200), "expected blas_a hits");
    assert!(expected.chunks_exact(4).any(|p| p[0] == 90), "expected transformed blas_b hits");
    assert!(expected.chunks_exact(4).any(|p| p == [0, 0, 0, 255]), "expected background misses");

    let native_residency_set = render_triangle_scene(&ndev, &nq, false);
    assert_eq!(native_residency_set, expected, "fragment ray query (MTLResidencySet) must match wgpu pixel-for-pixel");

    let native_bundle = render_triangle_scene(&ndev, &nq, true);
    assert_eq!(native_bundle, expected, "RenderBundle ray query must match wgpu pixel-for-pixel");

    // Exercise macOS 13-14 `useResource` fallback path live on macOS 15+ hardware.
    let md = ndev.as_custom::<MetalDevice>().expect("native MetalDevice");
    md.shared.set_force_legacy_residency(true);
    let native_legacy = render_triangle_scene(&ndev, &nq, false);
    md.shared.set_force_legacy_residency(false);
    assert_eq!(native_legacy, expected, "fragment ray query (legacy useResource fallback) must match wgpu pixel-for-pixel");
}

#[test]
fn compute_aabb_ray_query_and_derived_layout_match_wgpu() {
    let native = native_adapter();
    let Some((ndev, nq)) = rt_device(&native) else {
        eprintln!("skipped: Metal adapter lacks EXPERIMENTAL_RAY_QUERY");
        return;
    };
    let native_words = run_aabb_compute(&ndev, &nq);
    assert_eq!(native_words, vec![(0x37 << 8) | 1, 0, (0x37 << 8) | 2, (0x37 << 8) | 2]);

    let md = ndev.as_custom::<MetalDevice>().expect("native MetalDevice");
    md.shared.set_force_legacy_residency(true);
    let legacy_words = run_aabb_compute(&ndev, &nq);
    md.shared.set_force_legacy_residency(false);
    assert_eq!(legacy_words, native_words, "compute AABB ray query (legacy useResource) must match");

    let wgpu_ad = wgpu_metal_adapter();
    if let Some((wdev, wq)) = rt_device(&wgpu_ad) {
        let wgpu_words = run_aabb_compute(&wdev, &wq);
        assert_eq!(native_words, wgpu_words, "compute AABB ray query must match wgpu byte-for-byte");
    }
}

#[test]
fn blas_and_tlas_refit_updates_hit_results() {
    let native = native_adapter();
    let Some((device, queue)) = rt_device(&native) else {
        eprintln!("skipped: Metal adapter lacks EXPERIMENTAL_RAY_QUERY");
        return;
    };
    let left: [[f32; 3]; 3] = [[-0.9, -0.8, 0.0], [-0.1, -0.8, 0.0], [-0.5, 0.8, 0.0]];
    let right: [[f32; 3]; 3] = [[0.1, -0.8, 0.0], [0.9, -0.8, 0.0], [0.5, 0.8, 0.0]];
    let vbuf = upload_buffer(&device, &queue, BufferUsages::BLAS_INPUT, bytemuck::cast_slice(&left));
    let size = BlasTriangleGeometrySizeDescriptor {
        vertex_format: VertexFormat::Float32x3,
        vertex_count: 3,
        index_format: None,
        index_count: None,
        flags: GeoFlags::OPAQUE,
    };
    let blas = device.create_blas(
        &CreateBlasDescriptor {
            label: Some("refit_blas"),
            flags: AsFlags::ALLOW_UPDATE | AsFlags::PREFER_FAST_BUILD,
            update_mode: UpdateMode::PreferUpdate,
        },
        BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size.clone()] },
    );
    let mut tlas = device.create_tlas(&CreateTlasDescriptor {
        label: Some("refit_tlas"),
        max_instances: 1,
        flags: AsFlags::ALLOW_UPDATE | AsFlags::PREFER_FAST_BUILD,
        update_mode: UpdateMode::PreferUpdate,
    });
    let identity: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    tlas[0] = Some(TlasInstance::new(&blas, identity, 180, 0xFF));

    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: None,
        source: ShaderSource::Wgsl(FRAG_RAY_QUERY_WGSL.into()),
    });
    let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL })],
        }),
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[BindGroupEntry { binding: 0, resource: tlas.as_binding() }],
    });
    let target = device.create_texture(&TextureDescriptor {
        label: None,
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    let trace = |t: &wgpu::Tlas| -> Vec<u8> {
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let entry = BlasBuildEntry {
            blas: &blas,
            geometry: BlasGeometries::TriangleGeometries(vec![BlasTriangleGeometry {
                size: &size,
                vertex_buffer: &vbuf,
                first_vertex: 0,
                vertex_stride: 12,
                index_buffer: None,
                first_index: None,
                transform_buffer: None,
                transform_buffer_offset: None,
            }]),
        };
        enc.build_acceleration_structures([&entry], [t]);
        {
            let mut pass = enc.begin_render_pass(&RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([enc.finish()]);
        read_texture_rgba8(&device, &queue, &target)
    };

    let before = trace(&tlas);
    // Pixel (4, 8) is on the left half; pixel (12, 8) is on the right half.
    assert_eq!(before[(8 * 16 + 4) * 4], 180, "initial build should hit left half");
    assert_eq!(before[(8 * 16 + 12) * 4], 0, "initial build should miss right half");

    queue.write_buffer(&vbuf, 0, bytemuck::cast_slice(&right));
    let after = trace(&tlas);
    assert_eq!(after[(8 * 16 + 4) * 4], 0, "refit should now miss left half");
    assert_eq!(after[(8 * 16 + 12) * 4], 180, "refit should now hit right half");
}

#[test]
fn blas_compaction_produces_traceable_compacted_blas() {
    let native = native_adapter();
    let Some((device, queue)) = rt_device(&native) else {
        eprintln!("skipped: Metal adapter lacks EXPERIMENTAL_RAY_QUERY");
        return;
    };
    let verts: [[f32; 3]; 3] = [[-0.8, -0.8, 0.0], [0.8, -0.8, 0.0], [0.0, 0.8, 0.0]];
    let vbuf = upload_buffer(&device, &queue, BufferUsages::BLAS_INPUT, bytemuck::cast_slice(&verts));
    let size = BlasTriangleGeometrySizeDescriptor {
        vertex_format: VertexFormat::Float32x3,
        vertex_count: 3,
        index_format: None,
        index_count: None,
        flags: GeoFlags::OPAQUE,
    };
    let blas = device.create_blas(
        &CreateBlasDescriptor {
            label: Some("compactable"),
            flags: AsFlags::ALLOW_COMPACTION | AsFlags::PREFER_FAST_TRACE,
            update_mode: UpdateMode::Build,
        },
        BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size.clone()] },
    );
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let entry = BlasBuildEntry {
        blas: &blas,
        geometry: BlasGeometries::TriangleGeometries(vec![BlasTriangleGeometry {
            size: &size,
            vertex_buffer: &vbuf,
            first_vertex: 0,
            vertex_stride: 12,
            index_buffer: None,
            first_index: None,
            transform_buffer: None,
            transform_buffer_offset: None,
        }]),
    };
    enc.build_acceleration_structures([&entry], []);
    queue.submit([enc.finish()]);

    assert!(!blas.ready_for_compaction());
    let done = Arc::new(AtomicBool::new(false));
    let done_cb = done.clone();
    blas.prepare_compaction_async(move |res| {
        assert!(res.is_ok(), "prepare_compaction_async failed: {res:?}");
        done_cb.store(true, Ordering::Release);
    });
    let _status = device.poll(PollType::wait_indefinitely()).expect("poll compaction prepare");
    assert!(done.load(Ordering::Acquire));
    assert!(blas.ready_for_compaction());

    let compacted = queue.compact_blas(&blas);
    assert!(compacted.handle().is_some());
    drop(blas);

    let mut tlas = device.create_tlas(&CreateTlasDescriptor {
        label: Some("compacted_tlas"),
        max_instances: 1,
        flags: AsFlags::PREFER_FAST_TRACE,
        update_mode: UpdateMode::Build,
    });
    let identity: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    tlas[0] = Some(TlasInstance::new(&compacted, identity, 222, 0xFF));

    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: None,
        source: ShaderSource::Wgsl(FRAG_RAY_QUERY_WGSL.into()),
    });
    let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL })],
        }),
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[BindGroupEntry { binding: 0, resource: tlas.as_binding() }],
    });
    let target = device.create_texture(&TextureDescriptor {
        label: None,
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.build_acceleration_structures([], [&tlas]);
    {
        let mut pass = enc.begin_render_pass(&RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
    queue.submit([enc.finish()]);
    let px = read_texture_rgba8(&device, &queue, &target);
    assert_eq!(px[(8 * 16 + 8) * 4], 222, "compacted BLAS center pixel must hit");
}

#[test]
#[allow(unsafe_code)]
fn ray_query_validation_errors_and_oom_report_to_error_scopes_without_panicking() {
    // Verify wire-format equality against Metal's C struct layout.
    let transform = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0];
    let encoded = crate::ray_query::encode_indirect_instance_descriptor(transform, 0x5A, 0x0001_2345, 0xDEAD_BEEF_1234_5678);
    // SAFETY: dummy handle value used purely for memory-layout comparison, never submitted to Metal.
    let dummy_id = unsafe { MTLResourceID::from_raw(0xDEAD_BEEF_1234_5678) };
    let mtl = MTLIndirectAccelerationStructureInstanceDescriptor {
        transformationMatrix: MTLPackedFloat4x3 {
            columns: [
                MTLPackedFloat3 { x: 1.0, y: 5.0, z: 9.0 },
                MTLPackedFloat3 { x: 2.0, y: 6.0, z: 10.0 },
                MTLPackedFloat3 { x: 3.0, y: 7.0, z: 11.0 },
                MTLPackedFloat3 { x: 4.0, y: 8.0, z: 12.0 },
            ],
        },
        options: MTLAccelerationStructureInstanceOptions::None,
        mask: 0x5A,
        intersectionFunctionTableOffset: 0,
        userID: 0x0001_2345,
        accelerationStructureID: dummy_id,
    };
    // SAFETY: `MTLIndirectAccelerationStructureInstanceDescriptor` is a packed `#[repr(C)]` POD of 72 bytes.
    let mtl_bytes = unsafe {
        std::slice::from_raw_parts(
            (&raw const mtl).cast::<u8>(),
            std::mem::size_of::<MTLIndirectAccelerationStructureInstanceDescriptor>(),
        )
    };
    assert_eq!(encoded.as_slice(), mtl_bytes);

    let adapter = native_adapter();
    // 1. Device WITHOUT EXPERIMENTAL_RAY_QUERY reports Validation instead of panicking.
    let (no_rt, no_rt_q) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .expect("base device");
    let scope = no_rt.push_error_scope(ErrorFilter::Validation);
    let inv_blas = no_rt.create_blas(
        &CreateBlasDescriptor { label: None, flags: AsFlags::empty(), update_mode: UpdateMode::Build },
        BlasGeometrySizeDescriptors::Triangles { descriptors: Vec::new() },
    );
    assert!(inv_blas.handle().is_none());
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let scope = no_rt.push_error_scope(ErrorFilter::Validation);
    let _inv_tlas = no_rt.create_tlas(&CreateTlasDescriptor {
        label: None,
        max_instances: 1,
        flags: AsFlags::empty(),
        update_mode: UpdateMode::Build,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let scope = no_rt.push_error_scope(ErrorFilter::Validation);
    let _inv_compacted = no_rt_q.compact_blas(&inv_blas);
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    // 2. Device WITH EXPERIMENTAL_RAY_QUERY reports Validation / OOM cleanly.
    let Some((device, queue)) = rt_device(&adapter) else { return };

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _bad_tlas = device.create_tlas(&CreateTlasDescriptor {
        label: Some("bad_flag"),
        max_instances: 1,
        flags: AsFlags::USE_TRANSFORM,
        update_mode: UpdateMode::Build,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let unbuilt = device.create_blas(
        &CreateBlasDescriptor { label: Some("unbuilt"), flags: AsFlags::ALLOW_COMPACTION, update_mode: UpdateMode::Build },
        BlasGeometrySizeDescriptors::Triangles { descriptors: Vec::new() },
    );
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let got_err = Arc::new(AtomicBool::new(false));
    let got_err_cb = got_err.clone();
    unbuilt.prepare_compaction_async(move |r| {
        if r.is_err() { got_err_cb.store(true, Ordering::Release); }
    });
    assert!(got_err.load(Ordering::Acquire));
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _bad_compact = queue.compact_blas(&unbuilt);
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let mut tlas = device.create_tlas(&CreateTlasDescriptor {
        label: Some("unbuilt_ref"),
        max_instances: 1,
        flags: AsFlags::empty(),
        update_mode: UpdateMode::Build,
    });
    let identity: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    tlas[0] = Some(TlasInstance::new(&unbuilt, identity, 0, 0xFF));
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.build_acceleration_structures([], [&tlas]);
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    // Fault-injected OOM on create_blas reports ErrorFilter::OutOfMemory without panicking.
    let md = device.as_custom::<MetalDevice>().expect("native MetalDevice");
    md.shared.set_faults(super::device::fault::ACCELERATION_STRUCTURE);
    let scope = device.push_error_scope(ErrorFilter::OutOfMemory);
    let oom_blas = device.create_blas(
        &CreateBlasDescriptor { label: Some("oom"), flags: AsFlags::empty(), update_mode: UpdateMode::Build },
        BlasGeometrySizeDescriptors::Triangles { descriptors: Vec::new() },
    );
    assert!(oom_blas.handle().is_none());
    assert!(rune_core::task::block_on(scope.pop()).is_some());
}