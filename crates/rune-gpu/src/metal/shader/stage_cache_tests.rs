//! Unit and live-device regression tests for the per-device Metal WGSL stage cache (#9148).

#![forbid(unsafe_code)]

use std::num::NonZeroU32;

use crate::metal::layout::{BindGroupLayout, PipelineLayout};
use crate::metal::shader::{BindTarget, EntryPointResources, ResourceBinding, ShaderStage};
use crate::msl_version::encode_msl_version;
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, ShaderRuntimeChecks, ShaderStages,
};

use super::{CachedStage, StageCache, StageCacheKey, pack_checks};

fn sample_key(tag: u8) -> StageCacheKey {
    StageCacheKey {
        source_hash: [tag; 32],
        checks_bits: pack_checks(&ShaderRuntimeChecks::checked()),
        stage: ShaderStage::Fragment,
        entry_point: Some(Box::from("fs_main")),
        constants: Box::default(),
        resources: EntryPointResources::default(),
        immediates_size: 0,
        binding_arrays: Box::default(),
        points: false,
        msl_lang: encode_msl_version((3, 1)),
        compile_fn: 1,
    }
}

fn sample_val(id: usize) -> CachedStage<usize> {
    CachedStage {
        function: id,
        sized: Box::default(),
        workgroup: [0; 3],
        workgroup_memory: Box::default(),
    }
}

#[test]
fn lru_eviction_and_duplicate_insert_displacement() {
    let mut cache = StageCache::with_capacity(3);
    let (ka, kb, kc, kd) = (sample_key(1), sample_key(2), sample_key(3), sample_key(4));

    assert_eq!(cache.insert(ka.clone(), sample_val(10)), None);
    assert_eq!(cache.insert(kb.clone(), sample_val(20)), None);
    assert_eq!(cache.insert(kc.clone(), sample_val(30)), None);
    assert_eq!(cache.stats(), (0, 0, 3));

    // Touch A so B becomes the least-recently used entry.
    assert_eq!(cache.get(&ka).map(|v| v.function), Some(10));
    assert_eq!(cache.insert(kd.clone(), sample_val(40)), Some(20));
    assert!(cache.get(&kb).is_none());
    assert_eq!(cache.get(&ka).map(|v| v.function), Some(10));
    assert_eq!(cache.get(&kc).map(|v| v.function), Some(30));
    assert_eq!(cache.get(&kd).map(|v| v.function), Some(40));
    assert_eq!(cache.stats(), (4, 1, 3));

    // Concurrent-compile duplicate replaces in place and returns the displaced function.
    assert_eq!(cache.insert(kc.clone(), sample_val(31)), Some(30));
    assert_eq!(cache.get(&kc).map(|v| v.function), Some(31));
    assert_eq!(cache.stats(), (5, 1, 3));

    // Zero-capacity cache drops immediately without retaining entries.
    let mut zero = StageCache::with_capacity(0);
    assert_eq!(zero.insert(ka.clone(), sample_val(99)), Some(99));
    assert!(zero.get(&ka).is_none());
    assert_eq!(zero.stats(), (0, 1, 0));
}

#[test]
fn key_distinguishes_all_eleven_fields_and_float_bit_patterns() {
    let base = sample_key(7);
    let mut variants = vec![base.clone()];

    let push = |variants: &mut Vec<StageCacheKey>, mutate: fn(&mut StageCacheKey)| {
        let mut k = base.clone();
        mutate(&mut k);
        variants.push(k);
    };

    push(&mut variants, |k| k.source_hash[0] ^= 1);
    for bit in 0..6u8 {
        let mut checks = ShaderRuntimeChecks::checked();
        match bit {
            0 => checks.bounds_checks = !checks.bounds_checks,
            1 => checks.force_loop_bounding = !checks.force_loop_bounding,
            2 => checks.ray_query_initialization_tracking = !checks.ray_query_initialization_tracking,
            3 => checks.task_shader_dispatch_tracking = !checks.task_shader_dispatch_tracking,
            4 => checks.mesh_shader_primitive_indices_clamp = !checks.mesh_shader_primitive_indices_clamp,
            _ => checks.int_div_checks = !checks.int_div_checks,
        }
        let mut k = base.clone();
        k.checks_bits = pack_checks(&checks);
        variants.push(k);
    }
    push(&mut variants, |k| k.stage = ShaderStage::Vertex);
    push(&mut variants, |k| k.stage = ShaderStage::Compute);
    push(&mut variants, |k| k.entry_point = None);
    push(&mut variants, |k| k.entry_point = Some(Box::from("fs_other")));
    for bits in [
        0.0f64.to_bits(),
        (-0.0f64).to_bits(),
        1.0f64.to_bits(),
        0x7ff8_0000_0000_0001u64,
        0x7ff8_0000_0000_0002u64,
    ] {
        let mut k = base.clone();
        k.constants = Box::from([(Box::from("g"), bits)]);
        variants.push(k);
    }
    push(&mut variants, |k| k.resources.immediates_buffer = Some(0));
    push(&mut variants, |k| k.resources.sizes_buffer = Some(2));
    push(&mut variants, |k| {
        k.resources.insert(
            ResourceBinding { group: 0, binding: 0 },
            BindTarget { buffer: Some(0), mutable: false, ..Default::default() },
        );
    });
    push(&mut variants, |k| {
        k.resources.insert(
            ResourceBinding { group: 0, binding: 0 },
            BindTarget { buffer: Some(0), mutable: true, ..Default::default() },
        );
    });
    push(&mut variants, |k| k.immediates_size = 16);
    push(&mut variants, |k| k.binding_arrays = Box::from([(0, 0, 4)]));
    push(&mut variants, |k| k.binding_arrays = Box::from([(0, 0, 8)]));
    push(&mut variants, |k| k.points = true);
    variants.push(base.clone().with_msl_lang((3, 0)));
    push(&mut variants, |k| k.compile_fn = 2);

    let mut cache = StageCache::with_capacity(64);
    for (idx, key) in variants.iter().enumerate() {
        assert_eq!(cache.insert(key.clone(), sample_val(idx)), None, "variant {idx} collided");
    }
    assert_eq!(cache.stats(), (0, 0, variants.len()));

    // Identical NaN bit payloads hit the same cache entry.
    let mut nan_a = base.clone();
    nan_a.constants = Box::from([(Box::from("n"), 0x7ff8_0000_0000_0001u64)]);
    let nan_b = nan_a.clone();
    assert_eq!(cache.insert(nan_a, sample_val(777)), None);
    assert_eq!(cache.get(&nan_b).map(|v| v.function), Some(777));

    // `LayoutRaw::stage_binding_arrays` filters by stage visibility and orders by (group, binding).
    let bgl0 = BindGroupLayout::from_entries_unchecked(&[
        BindGroupLayoutEntry {
            binding: 2,
            visibility: ShaderStages::VERTEX_FRAGMENT,
            ty: BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: NonZeroU32::new(4),
        },
        BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: NonZeroU32::new(2),
        },
        BindGroupLayoutEntry {
            binding: 1,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        },
    ]);
    let bgl1 = BindGroupLayout::from_entries_unchecked(&[BindGroupLayoutEntry {
        binding: 0,
        visibility: ShaderStages::VERTEX,
        ty: BindingType::Buffer { ty: BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: NonZeroU32::new(8),
    }]);
    let pl = PipelineLayout::try_from_groups(&[Some(&bgl0), Some(&bgl1)], 0).expect("layout");
    assert_eq!(&*pl.raw.stage_binding_arrays(0), &[(0, 2, 4), (1, 0, 8)]);
    assert_eq!(&*pl.raw.stage_binding_arrays(1), &[(0, 0, 2), (0, 2, 4)]);
    assert!(pl.raw.stage_binding_arrays(2).is_empty());
}

#[test]
fn stage_cache_key_ignores_resource_insertion_order() {
    let mut asc = sample_key(9);
    asc.resources.insert(
        ResourceBinding { group: 0, binding: 0 },
        BindTarget { buffer: Some(0), mutable: false, ..Default::default() },
    );
    asc.resources.insert(
        ResourceBinding { group: 0, binding: 2 },
        BindTarget { buffer: Some(2), mutable: true, ..Default::default() },
    );
    asc.resources.insert(
        ResourceBinding { group: 1, binding: 0 },
        BindTarget { texture: Some(0), ..Default::default() },
    );

    let mut scrambled = sample_key(9);
    scrambled.resources.insert(
        ResourceBinding { group: 1, binding: 0 },
        BindTarget { texture: Some(0), ..Default::default() },
    );
    scrambled.resources.insert(
        ResourceBinding { group: 0, binding: 2 },
        BindTarget { buffer: Some(9), mutable: false, ..Default::default() },
    );
    scrambled.resources.insert(
        ResourceBinding { group: 0, binding: 0 },
        BindTarget { buffer: Some(0), mutable: false, ..Default::default() },
    );
    scrambled.resources.insert(
        ResourceBinding { group: 0, binding: 2 },
        BindTarget { buffer: Some(2), mutable: true, ..Default::default() },
    );

    assert_eq!(asc, scrambled);
    let mut cache = StageCache::with_capacity(4);
    assert_eq!(cache.insert(asc, sample_val(42)), None);
    assert_eq!(cache.get(&scrambled).map(|v| v.function), Some(42));
}

#[cfg(feature = "metal-wgsl-compiler")]
mod live {
    use std::borrow::Cow;

    use crate::metal::exports;
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BlendState, BufferBindingType, BufferDescriptor,
        BufferUsages, COPY_BYTES_PER_ROW_ALIGNMENT, Color, ColorTargetState, ColorWrites,
        CommandEncoderDescriptor, CompareFunction, DepthBiasState, DepthStencilState,
        DeviceDescriptor, ErrorFilter, Extent3d, Face, InstanceDescriptor, LoadOp, MapMode,
        MultisampleState, Operations, PipelineCompilationOptions, PollType, PrimitiveState,
        PrimitiveTopology, RequestAdapterOptions, ShaderModuleDescriptor, ShaderSource,
        ShaderStages, StencilState, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout,
        TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor, VertexAttribute,
        VertexBufferLayout, VertexFormat, VertexStepMode,
    };

    const RENDER_WGSL: &str = r#"
@group(0) @binding(1) var<storage, read> buf: array<u32>;
override GAIN: f32 = 1.0;

@vertex
fn vs_main(@location(0) pos: vec2<f32>) -> @builtin(position) vec4<f32> {
    return vec4<f32>(pos, 0.0, 1.0);
}

@fragment
fn fs_a() -> @location(0) vec4<f32> {
    return vec4<f32>(f32(arrayLength(&buf)) / 4.0, GAIN, 0.0, 1.0);
}

@fragment
fn fs_b() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, GAIN, 1.0);
}
"#;

    const COMPUTE_WGSL: &str = r#"
@group(0) @binding(0) var<storage, read_write> data: array<u32>;
var<workgroup> scratch: array<u32, 4>;

@compute @workgroup_size(4)
fn main(@builtin(local_invocation_index) lid: u32) {
    scratch[lid] = data[lid] + arrayLength(&data);
    workgroupBarrier();
    data[lid] = scratch[3u - lid];
}
"#;

    fn open_metal() -> Option<(exports::Device, exports::Queue)> {
        crate::register_wgsl_compiler();
        let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
                .ok()?;
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
    }

    fn stats(device: &exports::Device) -> (u64, u64, usize) {
        device.0.shared.stage_cache_stats()
    }

    fn with_no_errors<R>(device: &exports::Device, f: impl FnOnce() -> R) -> R {
        let val = device.push_error_scope(ErrorFilter::Validation);
        let internal = device.push_error_scope(ErrorFilter::Internal);
        let out = f();
        let ie = rune_core::task::block_on(internal.pop());
        let ve = rune_core::task::block_on(val.pop());
        assert!(ie.is_none(), "unexpected Metal internal error: {ie:?}");
        assert!(ve.is_none(), "unexpected Metal validation error: {ve:?}");
        out
    }

    fn wgsl_module(device: &exports::Device, label: &str, src: &str) -> exports::ShaderModule {
        device.create_shader_module(ShaderModuleDescriptor {
            label: Some(label),
            source: ShaderSource::Wgsl(Cow::Borrowed(src)),
        })
    }

    fn draw_4x4(
        device: &exports::Device,
        queue: &exports::Queue,
        pipeline: &exports::RenderPipeline,
        bg: &exports::BindGroup,
        vb: &exports::Buffer,
    ) -> [u8; 4] {
        let rt = device.create_texture(&exports::TextureDescriptor {
            label: Some("rt"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = rt.create_view(&TextureViewDescriptor::default());
        let rb = device.create_buffer(&BufferDescriptor {
            label: Some("rb"),
            size: u64::from(COPY_BYTES_PER_ROW_ALIGNMENT) * 4,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.set_pipeline(pipeline);
            rp.set_bind_group(0, bg, &[]);
            rp.set_vertex_buffer(0, vb.slice(..));
            rp.draw(0..3, 0..1);
        }
        enc.copy_texture_to_buffer(
            rt.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &rb,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(COPY_BYTES_PER_ROW_ALIGNMENT),
                    rows_per_image: Some(4),
                },
            },
            Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        );
        enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll draw");
        let px = {
            let mapped = rb.slice(..).get_mapped_range().expect("mapped");
            let first = [mapped[0], mapped[1], mapped[2], mapped[3]];
            let stride = COPY_BYTES_PER_ROW_ALIGNMENT as usize;
            for y in 0..4usize {
                for cell in mapped[y * stride..y * stride + 16].chunks_exact(4) {
                    assert_eq!(cell, first);
                }
            }
            first
        };
        rb.unmap();
        px
    }

    #[test]
    fn render_pipeline_state_variants_hit_cache_and_preserve_sized_readback() {
        let Some((device, queue)) = open_metal() else { return };
        with_no_errors(&device, || {
            let module = wgsl_module(&device, "render", RENDER_WGSL);
            let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
                label: Some("bgl"),
                entries: &[BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });
            let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
                label: Some("pl"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            let attr = [VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
            let make = |blend, depth_stencil, cull_mode, count, stride| {
                device.create_render_pipeline(&exports::RenderPipelineDescriptor {
                    label: Some("var"),
                    layout: Some(&pl),
                    vertex: exports::VertexState {
                        module: &module,
                        entry_point: Some("vs_main"),
                        compilation_options: PipelineCompilationOptions::default(),
                        buffers: &[Some(VertexBufferLayout {
                            array_stride: stride,
                            step_mode: VertexStepMode::Vertex,
                            attributes: &attr,
                        })],
                    },
                    primitive: PrimitiveState { cull_mode, ..Default::default() },
                    depth_stencil,
                    multisample: MultisampleState { count, ..Default::default() },
                    fragment: Some(exports::FragmentState {
                        module: &module,
                        entry_point: Some("fs_a"),
                        compilation_options: PipelineCompilationOptions::default(),
                        targets: &[Some(ColorTargetState {
                            format: TextureFormat::Rgba8Unorm,
                            blend,
                            write_mask: ColorWrites::ALL,
                        })],
                    }),
                    multiview_mask: None,
                    cache: None,
                })
            };

            let p_base = make(None, None, None, 1, 8);
            assert_eq!(stats(&device), (0, 2, 2));
            let p_blend = make(Some(BlendState::ALPHA_BLENDING), None, None, 1, 8);
            assert_eq!(stats(&device), (2, 2, 2));
            let _p_depth = make(
                None,
                Some(DepthStencilState {
                    format: TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(CompareFunction::Less),
                    stencil: StencilState::default(),
                    bias: DepthBiasState::default(),
                }),
                None,
                1,
                8,
            );
            assert_eq!(stats(&device), (4, 2, 2));
            let p_cull = make(None, None, Some(Face::Back), 1, 8);
            assert_eq!(stats(&device), (6, 2, 2));
            let mut expected_hits = 6;
            if device.raw_metal_device().supports_texture_sample_count(4) {
                let _p_msaa = make(None, None, None, 4, 8);
                expected_hits += 2;
                assert_eq!(stats(&device), (expected_hits, 2, 2));
            }
            let p_stride = make(None, None, None, 1, 16);
            expected_hits += 2;
            assert_eq!(stats(&device), (expected_hits, 2, 2));

            let storage = device.create_buffer(&BufferDescriptor {
                label: Some("sbuf"),
                size: 16,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&storage, 0, bytemuck::cast_slice(&[1u32, 2, 3, 4]));
            let bg = device.create_bind_group(&exports::BindGroupDescriptor {
                label: Some("bg"),
                layout: &bgl,
                entries: &[exports::BindGroupEntry { binding: 1, resource: storage.as_entire_binding() }],
            });
            let vb8 = device.create_buffer(&BufferDescriptor {
                label: Some("vb8"),
                size: 24,
                usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&vb8, 0, bytemuck::cast_slice(&[-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0]));
            let vb16 = device.create_buffer(&BufferDescriptor {
                label: Some("vb16"),
                size: 48,
                usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(
                &vb16,
                0,
                bytemuck::cast_slice(&[-1.0f32, -1.0, 0.0, 0.0, 3.0, -1.0, 0.0, 0.0, -1.0, 3.0, 0.0, 0.0]),
            );

            assert_eq!(draw_4x4(&device, &queue, &p_base, &bg, &vb8), [255, 255, 0, 255]);
            assert_eq!(draw_4x4(&device, &queue, &p_blend, &bg, &vb8), [255, 255, 0, 255]);
            assert_eq!(draw_4x4(&device, &queue, &p_cull, &bg, &vb8), [255, 255, 0, 255]);
            assert_eq!(draw_4x4(&device, &queue, &p_stride, &bg, &vb16), [255, 255, 0, 255]);
        });
    }

    #[test]
    fn distinct_keys_miss_only_changed_stage() {
        let Some((device, _queue)) = open_metal() else { return };
        with_no_errors(&device, || {
            let module = wgsl_module(&device, "render_keys", RENDER_WGSL);
            let s_ro = BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            };
            let extra_ro = BindGroupLayoutEntry { binding: 2, ..s_ro };
            let extra_rw = BindGroupLayoutEntry {
                binding: 2,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                ..s_ro
            };
            let u_pad = BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            };
            let bgl_a = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor { label: None, entries: &[s_ro, extra_ro] });
            let bgl_slot = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor { label: None, entries: &[u_pad, s_ro, extra_ro] });
            let bgl_rw = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor { label: None, entries: &[s_ro, extra_rw] });
            let pl = |bgl: &exports::BindGroupLayout, imm: u32| {
                device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
                    label: None,
                    bind_group_layouts: &[Some(bgl)],
                    immediate_size: imm,
                })
            };
            let (pl_a, pl_slot, pl_rw, pl_imm16, pl_imm32) = (
                pl(&bgl_a, 0),
                pl(&bgl_slot, 0),
                pl(&bgl_rw, 0),
                pl(&bgl_a, 16),
                pl(&bgl_a, 32),
            );
            let attr = [VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 }];
            let build = |layout: &exports::PipelineLayout, topology: PrimitiveTopology, fs_entry: &str, constants: &[(&str, f64)]| {
                let _p = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
                    label: None,
                    layout: Some(layout),
                    vertex: exports::VertexState {
                        module: &module,
                        entry_point: Some("vs_main"),
                        compilation_options: PipelineCompilationOptions::default(),
                        buffers: &[Some(VertexBufferLayout {
                            array_stride: 8,
                            step_mode: VertexStepMode::Vertex,
                            attributes: &attr,
                        })],
                    },
                    primitive: PrimitiveState { topology, ..Default::default() },
                    depth_stencil: None,
                    multisample: MultisampleState::default(),
                    fragment: Some(exports::FragmentState {
                        module: &module,
                        entry_point: Some(fs_entry),
                        compilation_options: PipelineCompilationOptions { constants, zero_initialize_workgroup_memory: true },
                        targets: &[Some(ColorTargetState {
                            format: TextureFormat::Rgba8Unorm,
                            blend: None,
                            write_mask: ColorWrites::ALL,
                        })],
                    }),
                    multiview_mask: None,
                    cache: None,
                });
            };

            build(&pl_a, PrimitiveTopology::TriangleList, "fs_a", &[]);
            assert_eq!(stats(&device), (0, 2, 2));
            build(&pl_a, PrimitiveTopology::TriangleList, "fs_a", &[("GAIN", 0.5)]);
            assert_eq!(stats(&device), (1, 3, 3), "fragment override misses only fragment");
            build(&pl_slot, PrimitiveTopology::TriangleList, "fs_a", &[]);
            assert_eq!(stats(&device), (2, 4, 4), "fragment slot shift misses only fragment");
            build(&pl_rw, PrimitiveTopology::TriangleList, "fs_a", &[]);
            assert_eq!(stats(&device), (3, 5, 5), "fragment mutability misses only fragment");
            build(&pl_imm16, PrimitiveTopology::TriangleList, "fs_a", &[]);
            assert_eq!(stats(&device), (3, 7, 7), "immediate_size 0 -> 16 misses both stages");
            build(&pl_imm32, PrimitiveTopology::TriangleList, "fs_a", &[]);
            assert_eq!(stats(&device), (3, 9, 9), "immediate_size 16 -> 32 misses both stages");
            build(&pl_a, PrimitiveTopology::PointList, "fs_a", &[]);
            assert_eq!(stats(&device), (3, 11, 11), "PointList toggles points for both stages");
            build(&pl_a, PrimitiveTopology::TriangleList, "fs_b", &[]);
            assert_eq!(stats(&device), (4, 12, 12), "fs_b misses while vs_main hits");
            build(&pl_a, PrimitiveTopology::TriangleList, "fs_b", &[]);
            assert_eq!(stats(&device), (6, 12, 12), "repeated fs_b hits both stages");
        });
    }

    #[test]
    fn compute_pipeline_caches_workgroup_and_sized_buffers() {
        let Some((device, queue)) = open_metal() else { return };
        with_no_errors(&device, || {
            let module = wgsl_module(&device, "compute", COMPUTE_WGSL);
            let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
                label: None,
                entries: &[BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::COMPUTE,
                    ty: BindingType::Buffer {
                        ty: BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });
            let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            let desc = exports::ComputePipelineDescriptor {
                label: Some("cp"),
                layout: Some(&pl),
                module: &module,
                entry_point: Some("main"),
                compilation_options: PipelineCompilationOptions::default(),
                cache: None,
            };
            let cp1 = device.create_compute_pipeline(&desc);
            assert_eq!(stats(&device), (0, 1, 1));
            let cp2 = device.create_compute_pipeline(&desc);
            assert_eq!(stats(&device), (1, 1, 1));

            for cp in [&cp1, &cp2] {
                let buf = device.create_buffer(&BufferDescriptor {
                    label: Some("data"),
                    size: 16,
                    usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
                let rb = device.create_buffer(&BufferDescriptor {
                    label: Some("rb"),
                    size: 16,
                    usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                queue.write_buffer(&buf, 0, bytemuck::cast_slice(&[10u32, 20, 30, 40]));
                let bg = device.create_bind_group(&exports::BindGroupDescriptor {
                    label: None,
                    layout: &bgl,
                    entries: &[exports::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
                });
                let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
                {
                    let mut pass = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
                    pass.set_pipeline(cp);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.dispatch_workgroups(1, 1, 1);
                }
                enc.copy_buffer_to_buffer(&buf, 0, &rb, 0, Some(16));
                enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
                queue.submit([enc.finish()]);
                device.poll(PollType::wait_indefinitely()).expect("poll compute");
                {
                    let mapped = rb.slice(..).get_mapped_range().expect("mapped");
                    let out: &[u32] = bytemuck::cast_slice(&mapped);
                    assert_eq!(out, &[44, 34, 24, 14]);
                }
                rb.unmap();
            }
        });
    }

    #[test]
    fn errors_are_not_cached_and_devices_are_isolated() {
        let Some((dev1, _q1)) = open_metal() else { return };
        let Some((dev2, _q2)) = open_metal() else { return };
        let empty_pl = dev1.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[],
            immediate_size: 0,
        });

        let val = dev1.push_error_scope(ErrorFilter::Validation);
        let internal = dev1.push_error_scope(ErrorFilter::Internal);
        let valid_mod = wgsl_module(&dev1, "valid", COMPUTE_WGSL);
        let _missing = dev1.create_compute_pipeline(&exports::ComputePipelineDescriptor {
            label: Some("missing"),
            layout: Some(&empty_pl),
            module: &valid_mod,
            entry_point: Some("does_not_exist"),
            compilation_options: PipelineCompilationOptions::default(),
            cache: None,
        });
        let ie = rune_core::task::block_on(internal.pop());
        let ve = rune_core::task::block_on(val.pop());
        assert!(ie.is_some() || ve.is_some(), "missing entry point must report an error");
        assert_eq!(stats(&dev1).2, 0, "failed stage compile must not populate cache");

        let val2 = dev1.push_error_scope(ErrorFilter::Validation);
        let internal2 = dev1.push_error_scope(ErrorFilter::Internal);
        let bad_mod = wgsl_module(&dev1, "bad", "@compute @workgroup_size(1) fn broken( {}");
        let _bad = dev1.create_compute_pipeline(&exports::ComputePipelineDescriptor {
            label: Some("bad"),
            layout: Some(&empty_pl),
            module: &bad_mod,
            entry_point: Some("broken"),
            compilation_options: PipelineCompilationOptions::default(),
            cache: None,
        });
        let ie2 = rune_core::task::block_on(internal2.pop());
        let ve2 = rune_core::task::block_on(val2.pop());
        assert!(ie2.is_some() || ve2.is_some(), "invalid WGSL must report an error");
        assert_eq!(stats(&dev1).2, 0, "invalid WGSL must not populate cache");

        let trivial = wgsl_module(&dev1, "trivial", "@compute @workgroup_size(1) fn main() {}");
        let _ok = dev1.create_compute_pipeline(&exports::ComputePipelineDescriptor {
            label: Some("ok"),
            layout: Some(&empty_pl),
            module: &trivial,
            entry_point: Some("main"),
            compilation_options: PipelineCompilationOptions::default(),
            cache: None,
        });
        assert_eq!((stats(&dev1).0, stats(&dev1).2), (0, 1));
        assert_eq!(stats(&dev2), (0, 0, 0), "separate device must have an isolated stage cache");
    }
}
